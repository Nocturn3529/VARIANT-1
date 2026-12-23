use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};

const APPROVED: u8 = 1;
const SENT: u8 = 2;
const CANCELLED: u8 = 3;

#[derive(Default, Clone)]
pub struct Enrollment(Option<Arc<AtomicU8>>);

impl From<bool> for Enrollment {
    fn from(approved: bool) -> Self {
        Self(approved.then(|| Arc::new(AtomicU8::new(APPROVED))))
    }
}

impl Enrollment {
    pub(super) fn approved(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|v| v.load(Ordering::Acquire) == APPROVED)
    }

    pub(super) fn begin(&self) -> bool {
        self.0.as_ref().is_some_and(|v| {
            v.compare_exchange(APPROVED, SENT, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })
    }

    pub fn cancel(&self) -> bool {
        self.0.as_ref().is_some_and(|v| {
            v.compare_exchange(APPROVED, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
                == Err(SENT)
        })
    }

    pub fn may_have_applied(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|v| v.load(Ordering::Acquire) == SENT)
    }
}

#[test]
fn dispatch_and_cancellation_share_one_decision() {
    let denied = Enrollment::default();
    assert!(!denied.begin());
    let early = Enrollment::from(true);
    assert!(!early.cancel());
    assert!(!early.begin());
    let late = Enrollment::from(true);
    assert!(late.clone().begin());
    assert!(late.cancel() && late.may_have_applied());
    assert!(!late.begin());
}
