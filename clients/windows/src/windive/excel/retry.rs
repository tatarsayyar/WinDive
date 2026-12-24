//! Retry a single rejected COM read, never a workflow that may already have written.
use super::*;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RPC_E_CALL_REJECTED;
use windows::core::Result as ComResult;

fn retryable(key: &str, flags: DISPATCH_FLAGS, guarded: bool) -> bool {
    flags == DISPATCH_PROPERTYGET
        || (flags == (DISPATCH_PROPERTYGET | DISPATCH_METHOD)
            && matches!(key, "Item" | "ChartObjects" | "SeriesCollection"))
        || (guarded && key == "Activate" && flags == DISPATCH_METHOD)
}

pub(super) fn member(
    obj: &IDispatch,
    key: &str,
    flags: DISPATCH_FLAGS,
    params: &DISPPARAMS,
    activation_guard: Option<&dyn Fn() -> bool>,
) -> ComResult<VARIANT> {
    let wide: Vec<_> = key.encode_utf16().chain([0]).collect();
    let once = || {
        let mut id = 0;
        let mut value = VARIANT::default();
        // SAFETY: all invocations stay on the owning apartment. Callers keep
        // the DISPPARAMS arguments alive until this synchronous call returns.
        unsafe {
            obj.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(wide.as_ptr()), 1, 0x409, &mut id)?;
            obj.Invoke(id, &GUID::zeroed(), 0x409, flags, params, Some(&mut value), None, None)?;
        }
        Ok(value)
    };
    if retryable(key, flags, activation_guard.is_some()) {
        read(once, || activation_guard.is_none_or(|valid| valid()))
    } else {
        once()
    }
}

pub(super) fn read<T>(request: impl FnMut() -> ComResult<T>, valid: impl Fn() -> bool) -> ComResult<T> {
    let epoch = user_input_count();
    let start = Instant::now();
    let current = || epoch != u64::MAX && epoch == user_input_count() && start.elapsed() < Duration::from_millis(200);
    backoff(request, |ms| {
        for _ in 0..ms / 8 {
            if !current() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        current() && valid()
    })
}

fn backoff<T>(mut request: impl FnMut() -> ComResult<T>, mut wait: impl FnMut(u64) -> bool) -> ComResult<T> {
    let mut result = request();
    for ms in [16, 40, 80] {
        if !matches!(&result, Err(e) if e.code() == RPC_E_CALL_REJECTED) || !wait(ms) {
            break;
        }
        result = request();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{Foundation::E_FAIL, System::Com::DISPATCH_PROPERTYPUT};
    use windows::core::Error;

    #[test]
    fn writes_and_unclassified_methods_are_single_shot() {
        let mixed = DISPATCH_METHOD | DISPATCH_PROPERTYGET;
        for name in ["Save", "Add", "Select", "SetSourceData", "Unknown"] {
            assert!(!retryable(name, DISPATCH_METHOD, true));
            assert!(!retryable(name, mixed, true));
        }
        assert!(!retryable("Text", DISPATCH_PROPERTYPUT, true));
        assert!(!retryable("ChartType", DISPATCH_PROPERTYPUT, true));
        assert!(!retryable("Activate", DISPATCH_METHOD, false));
        assert!(retryable("Activate", DISPATCH_METHOD, true));
        assert!(retryable("Saved", DISPATCH_PROPERTYGET, false));
        assert!(retryable("Item", mixed, false));
    }

    #[test]
    fn retries_only_rejected_calls_until_success_or_cancellation() {
        let rejected = || Err::<(), _>(Error::from_hresult(RPC_E_CALL_REJECTED));
        let mut attempts = [rejected(), rejected(), Ok(())].into_iter();
        let mut delays = Vec::new();
        backoff(|| attempts.next().unwrap(), |delay| { delays.push(delay); true }).unwrap();
        assert_eq!(delays, [16, 40]);
        let mut count = 0;
        let _ = backoff(|| { count += 1; rejected() }, |_| true);
        assert_eq!(count, 4);
        let _ = backoff(|| { count += 1; rejected() }, |_| false);
        assert_eq!(count, 5);
        let _ = backoff(|| Err::<(), _>(Error::from_hresult(E_FAIL)), |_| panic!("permanent error"));
    }
}
