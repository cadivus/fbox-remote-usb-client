//! Connection and device state machines and a bounded retry coordinator.
pub const MAX_TOGGLES: u32 = 2;
pub const ATTEMPT_BACKOFF_SECS: u64 = 5;
const MAX_ATTEMPTS: u32 = 3;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenResult {
    /// The session is up and the device runtime handle was obtained.
    Success {
        /// The runtime handle the box handed back.
        handle: u16,
    },
    StaleClaim,
    Transient(String),
}
pub trait BoxOracle {
    fn device_count(&self) -> usize;
    fn has_stale_claim(&self, index: usize) -> bool;
    fn open(&mut self, index: usize) -> OpenResult;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxState {
    #[default]
    Ready,
    Restarting,
    Offline,
}
#[derive(Debug, Clone, Default)]
pub struct BoxMachine {
    state: BoxState,
    toggles_used: u32,
}

impl BoxMachine {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn state(&self) -> BoxState {
        self.state
    }
    pub fn toggles_used(&self) -> u32 {
        self.toggles_used
    }
    pub fn is_ready(&self) -> bool {
        self.state == BoxState::Ready
    }
    pub fn start_toggle(&mut self) -> bool {
        if self.state == BoxState::Restarting || self.toggles_used >= MAX_TOGGLES {
            false
        } else {
            self.toggles_used += 1;
            self.state = BoxState::Restarting;
            true
        }
    }
    pub fn finish_toggle(&mut self, device_count_after: usize) {
        self.state = if device_count_after == 0 {
            BoxState::Offline
        } else {
            BoxState::Ready
        };
    }
}

// ---------------------------------------------------------------------------
// Device state machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceState {
    /// No session. Either freshly built, cleanly detached, or given up.
    #[default]
    Closed,
    Connecting,
    /// A live, claimable session exists.
    Connected,
    Recovering,
}
#[derive(Debug, Clone)]
pub struct Device {
    index: usize,
    state: DeviceState,
    /// Runtime handle the box handed back on the last successful open.
    handle: u16,
    transferred_since_close: bool,
}

impl Device {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            state: DeviceState::default(),
            handle: 0,
            transferred_since_close: false,
        }
    }
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn state(&self) -> DeviceState {
        self.state
    }
    pub fn handle(&self) -> u16 {
        self.handle
    }
    pub fn request_attach(&mut self) {
        self.state = DeviceState::Connecting;
    }
    /// Record a successful open: `Connecting → Connected`, store the handle.
    pub fn mark_connected(&mut self, handle: u16) {
        self.state = DeviceState::Connected;
        self.handle = handle;
    }
    pub fn mark_transfer_complete(&mut self) {
        self.transferred_since_close = true;
    }
    pub fn request_clean_detach(&mut self) -> Result<(), Device> {
        if self.transferred_since_close {
            self.state = DeviceState::Recovering;
            Err(self.clone())
        } else {
            self.state = DeviceState::Closed;
            Ok(())
        }
    }
    pub fn mark_session_lost(&mut self) {
        self.state = DeviceState::Recovering;
    }
    pub fn needs_recovery(&self) -> bool {
        self.state == DeviceState::Recovering
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    Recovered {
        handle: u16,
    },
    NeedsReplug,
    /// Transient — try again later.
    TryLater(String),
    NotNeeded,
}
#[derive(Debug, Clone)]
pub struct Coordinator {
    box_state: BoxMachine,
    devices: Vec<Device>,
    active: Option<usize>,
}

impl Coordinator {
    pub fn new(device_indices: usize) -> Self {
        Self {
            box_state: BoxMachine::new(),
            devices: (0..device_indices).map(Device::new).collect(),
            active: None,
        }
    }
    pub fn device(&self, index: usize) -> Option<&Device> {
        self.devices.get(index)
    }
    pub fn devices(&self) -> &[Device] {
        self.devices.as_slice()
    }
    pub fn recover(
        &mut self,
        index: usize,
        oracle: &mut dyn BoxOracle,
        backoff_sleep: &mut dyn FnMut(u64),
    ) -> RecoveryOutcome {
        if self.active.is_some() {
            return RecoveryOutcome::TryLater("another recovery in flight".to_string());
        }
        let dev = match self.devices.get_mut(index) {
            Some(d) => d,
            None => return RecoveryOutcome::TryLater("no device".to_string()),
        };
        if !dev.needs_recovery() {
            return RecoveryOutcome::NotNeeded;
        }

        self.active = Some(index);
        dev.request_attach();
        let mut terminal: Option<RecoveryOutcome> = None;

        for attempt in 0..MAX_ATTEMPTS {
            if oracle.device_count() == 0 {
                self.box_state = BoxMachine::new();
                self.box_state.finish_toggle(0); // -> Offline
                terminal = Some(RecoveryOutcome::NeedsReplug);
                break;
            }
            if oracle.has_stale_claim(index)
                && self.box_state.toggles_used() < MAX_TOGGLES
                && self.box_state.start_toggle()
            {
                backoff_sleep(ATTEMPT_BACKOFF_SECS);
                self.box_state.finish_toggle(oracle.device_count());
            }
            match oracle.open(index) {
                OpenResult::Success { handle } => {
                    dev.mark_connected(handle);
                    terminal = Some(RecoveryOutcome::Recovered { handle });
                    break;
                }
                OpenResult::StaleClaim => {}
                OpenResult::Transient(msg) => {
                    if terminal.is_none() {
                        terminal = Some(RecoveryOutcome::TryLater(msg.clone()));
                    }
                }
            }

            // 4) Back off between attempts.
            if attempt + 1 < MAX_ATTEMPTS {
                backoff_sleep(ATTEMPT_BACKOFF_SECS);
            }
        }

        match &terminal {
            Some(RecoveryOutcome::Recovered { .. }) => {}
            _ => {
                dev.mark_session_lost();
                if terminal.is_none() {
                    terminal = Some(RecoveryOutcome::TryLater("recovery gave up".to_string()));
                }
            }
        }

        self.active = None;
        terminal.expect("each pass sets a terminal outcome")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct FakeOracle {
        count: usize,
        stale: RefCell<bool>,
        opens: RefCell<Vec<OpenResult>>,
        slept: RefCell<u64>,
    }

    impl FakeOracle {
        fn new(count: usize, initial_stale: bool, opens: Vec<OpenResult>) -> Self {
            Self {
                count,
                stale: RefCell::new(initial_stale),
                opens: RefCell::new(opens),
                slept: RefCell::new(0),
            }
        }
        fn slept(&self) -> u64 {
            *self.slept.borrow()
        }
    }

    impl BoxOracle for FakeOracle {
        fn device_count(&self) -> usize {
            self.count
        }
        fn has_stale_claim(&self, _index: usize) -> bool {
            let v = *self.stale.borrow();
            self.stale.replace(false);
            v
        }
        fn open(&mut self, _index: usize) -> OpenResult {
            let mut o = self.opens.borrow_mut();
            if o.is_empty() {
                OpenResult::Transient("queue drained".to_string())
            } else {
                o.remove(0)
            }
        }
    }

    // No wall-clock waits in the hermetic tests; record the request instead.
    fn record_sleep(secs: u64, slot: &RefCell<u64>) {
        *slot.borrow_mut() += secs;
    }

    fn coord_with_one_device(needs_recovery: bool) -> Coordinator {
        let mut c = Coordinator::new(1);
        if needs_recovery {
            c.devices.get_mut(0).unwrap().mark_session_lost();
        }
        c
    }

    #[test]
    fn plain_reclaim_recovers() {
        let mut c = coord_with_one_device(true);
        let mut ok = FakeOracle::new(1, false, vec![OpenResult::Success { handle: 7 }]);
        match c.recover(0, &mut ok, &mut |_| {}) {
            RecoveryOutcome::Recovered { handle } => assert_eq!(handle, 7),
            other => panic!("expected Recovered, got {other:?}"),
        }
        assert_eq!(c.device(0).unwrap().state(), DeviceState::Connected);
        assert_eq!(c.box_state.toggles_used(), 0);
    }

    #[test]
    fn stale_claim_triggers_one_toggle_then_recovers() {
        let mut c = coord_with_one_device(true);
        let mut ok = FakeOracle::new(
            1,
            true,
            vec![OpenResult::StaleClaim, OpenResult::Success { handle: 9 }],
        );
        match c.recover(0, &mut ok, &mut |_| {}) {
            RecoveryOutcome::Recovered { handle } => assert_eq!(handle, 9),
            other => panic!("expected Recovered, got {other:?}"),
        }
        assert_eq!(c.box_state.toggles_used(), 1, "exactly one toggle");
    }

    #[test]
    fn no_devices_needs_replug() {
        let mut c = coord_with_one_device(true);
        let mut ok = FakeOracle::new(0, false, vec![]);
        match c.recover(0, &mut ok, &mut |_| {}) {
            RecoveryOutcome::NeedsReplug => { /* correct */ }
            other => panic!("expected NeedsReplug, got {other:?}"),
        }
        assert_eq!(c.box_state.state(), BoxState::Offline);
        assert_eq!(c.box_state.toggles_used(), 0, "must not toggle");
        assert_eq!(c.device(0).unwrap().state(), DeviceState::Recovering);
    }

    #[test]
    fn transient_exhausts_attempts_then_gives_up() {
        let mut c = coord_with_one_device(true);
        let mut ok = FakeOracle::new(
            1,
            false,
            vec![
                OpenResult::Transient("busy".into()),
                OpenResult::Transient("busy".into()),
                OpenResult::Transient("busy".into()),
            ],
        );
        match c.recover(0, &mut ok, &mut |_| {}) {
            RecoveryOutcome::TryLater(msg) => assert!(!msg.is_empty(), "{msg}"),
            other => panic!("expected TryLater, got {other:?}"),
        }
        assert_eq!(c.device(0).unwrap().state(), DeviceState::Recovering);
    }

    #[test]
    fn healthy_device_is_not_recovered() {
        let mut c = coord_with_one_device(false);
        let mut ok = FakeOracle::new(1, false, vec![OpenResult::Success { handle: 7 }]);
        assert_eq!(
            c.recover(0, &mut ok, &mut |_| {}),
            RecoveryOutcome::NotNeeded
        );
    }

    #[test]
    fn transfer_then_detach_routes_to_recovery() {
        let mut dev = Device::new(0);
        dev.request_attach();
        dev.mark_connected(0x1234);
        dev.mark_transfer_complete();
        assert!(dev.request_clean_detach().is_err());
        assert_eq!(dev.state(), DeviceState::Recovering);
        assert!(dev.needs_recovery());
    }

    #[test]
    fn clean_detach_with_no_transfer_closes() {
        let mut dev = Device::new(0);
        dev.request_attach();
        dev.mark_connected(0x1234);
        assert!(dev.request_clean_detach().is_ok());
        assert_eq!(dev.state(), DeviceState::Closed);
        assert!(!dev.needs_recovery());
    }

    #[test]
    fn toggle_budget_is_capped() {
        let mut b = BoxMachine::new();
        let mut started = 0u32;
        for _ in 0..(MAX_TOGGLES + 2) {
            if b.start_toggle() {
                started += 1;
                b.finish_toggle(1);
            }
        }
        assert_eq!(started, MAX_TOGGLES);
        assert_eq!(b.toggles_used(), MAX_TOGGLES);
    }

    #[test]
    fn backoff_is_requested_between_attempts() {
        // The transient path asks to back off between attempts.
        let mut c = coord_with_one_device(true);
        let mut ok = FakeOracle::new(
            1,
            false,
            vec![
                OpenResult::Transient("busy".into()),
                OpenResult::Transient("busy".into()),
                OpenResult::Transient("busy".into()),
            ],
        );
        let slept = RefCell::new(0u64);
        c.recover(0, &mut ok, &mut |secs| {
            record_sleep(secs, &slept);
        });
        assert!(
            *slept.borrow() >= 2 * ATTEMPT_BACKOFF_SECS,
            "should back off between the {MAX_ATTEMPTS} attempts, saw {}s",
            *slept.borrow()
        );
    }
}
