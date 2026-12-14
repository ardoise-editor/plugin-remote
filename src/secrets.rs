//! The passwords the user asked to keep: in the keychain of the system (the
//! Keychain of macOS, the Secret Service of Linux), and nowhere else.

#[cfg(all(not(test), any(target_os = "macos", target_os = "linux")))]
mod store {
    const SERVICE: &str = "Ardoise remote files";

    fn entry(account: &str) -> Option<keyring_core::Entry> {
        super::new_entry(SERVICE, account).ok()
    }

    pub fn set(account: &str, secret: &str) -> bool {
        entry(account).is_some_and(|e| e.set_password(secret).is_ok())
    }

    pub fn get(account: &str) -> Option<String> {
        entry(account)?.get_password().ok()
    }

    pub fn delete(account: &str) {
        if let Some(e) = entry(account) {
            let _ = e.delete_credential();
        }
    }
}

/// The tests leave the keychain of the person running them as it is; a
/// system without one keeps nothing.
#[cfg(any(test, not(any(target_os = "macos", target_os = "linux"))))]
mod store {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static MEMORY: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    pub fn set(account: &str, secret: &str) -> bool {
        if cfg!(test) {
            let mut memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
            let memory = memory.get_or_insert_default();
            memory.insert(account.to_string(), secret.to_string());
        }
        cfg!(test)
    }

    pub fn get(account: &str) -> Option<String> {
        let memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        memory.as_ref()?.get(account).cloned()
    }

    pub fn delete(account: &str) {
        let mut memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        memory.get_or_insert_default().remove(account);
    }
}

pub use store::{delete, get, set};

/// An entry of the secret store of the system, which is reached on first use (and again
/// after a failure: a session service may start late).
#[cfg(all(not(test), any(target_os = "macos", target_os = "linux")))]
fn new_entry(service: &str, user: &str) -> keyring_core::Result<keyring_core::Entry> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READY: AtomicBool = AtomicBool::new(false);
    if !READY.load(Ordering::Acquire) {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()?;
        #[cfg(target_os = "linux")]
        let store = dbus_secret_service_keyring_store::Store::new()?;
        keyring_core::set_default_store(store);
        READY.store(true, Ordering::Release);
    }
    keyring_core::Entry::new(service, user)
}
