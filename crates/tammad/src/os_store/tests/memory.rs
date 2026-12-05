use crate::os_store::StoreError;
use std::cell::RefCell;
use std::collections::BTreeMap;
use zeroize::Zeroizing;

// An unconfigured thread must never read credentials.
#[derive(Default)]
struct Memory {
    entries: BTreeMap<(String, String), Zeroizing<String>>,
    fault: Option<StoreError>,
}
thread_local! {
    static MEMORY: RefCell<Option<Memory>> = const { RefCell::new(None) };
}

fn access<T>(op: impl FnOnce(&mut Memory) -> T) -> std::result::Result<T, StoreError> {
    MEMORY.with_borrow_mut(|slot| {
        let memory = slot.as_mut().expect("keychain fixture must be installed");
        if let Some(fault) = memory.fault {
            return Err(fault);
        }
        Ok(op(memory))
    })
}

pub(super) fn get(
    service: &str,
    scope: &str,
) -> std::result::Result<Option<Zeroizing<String>>, StoreError> {
    access(|memory| memory.entries.get(&(service.into(), scope.into())).cloned())
}
pub(super) fn set(service: &str, scope: &str, value: &str) -> std::result::Result<(), StoreError> {
    access(|memory| {
        memory
            .entries
            .insert((service.into(), scope.into()), Zeroizing::new(value.into()));
    })
}
pub(super) fn delete(service: &str, scope: &str) -> std::result::Result<(), StoreError> {
    access(|memory| {
        memory.entries.remove(&(service.into(), scope.into()));
    })
}

pub(crate) fn install() {
    MEMORY.with_borrow_mut(|slot| *slot = Some(Memory::default()));
}
pub(crate) fn fail_with(error: Option<StoreError>) {
    MEMORY.with_borrow_mut(|slot| slot.as_mut().unwrap().fault = error);
}
