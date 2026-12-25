use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[test]
fn backend_sessions_expose_the_jp2k_session() {
    let sessions = CudaBackendSessions::default();

    assert_eq!(
        sessions
            .with_j2k(|session| Ok(session.submissions()))
            .unwrap(),
        0
    );
}

#[test]
fn backend_sessions_report_poisoned_jp2k_lock() {
    let j2k_sessions = CudaBackendSessions::new();
    let j2k_poison = j2k_sessions.clone();
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _ = j2k_poison.with_j2k::<()>(|_| panic!("poison J2K session"));
    }))
    .is_err());
    let j2k_error = j2k_sessions
        .with_j2k(|_| Ok(()))
        .expect_err("poisoned J2K session must be reported");
    assert!(j2k_error
        .to_string()
        .contains("J2K session lock is poisoned"));
}
