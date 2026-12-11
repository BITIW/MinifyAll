use anyhow::{anyhow, Result};
use std::{
    cell::Cell,
    panic::{self, AssertUnwindSafe},
};
thread_local! {static ACTIVE:Cell<bool>=const{Cell::new(false)};}
pub fn install_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if !ACTIVE.with(Cell::get) {
            previous(info);
        }
    }));
}
pub fn run<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    let previous = ACTIVE.with(|v| v.replace(true));
    let result = panic::catch_unwind(AssertUnwindSafe(f));
    ACTIVE.with(|v| v.set(previous));
    match result {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| p.downcast_ref::<&str>().copied())
                .unwrap_or("unknown panic");
            Err(anyhow!("codec panic contained; original preserved: {msg}"))
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn contains_panic() {
        assert!(super::run::<()>(|| panic!("index 129 out of 128")).is_err());
        assert_eq!(super::run(|| Ok(7)).unwrap(), 7);
    }
}
