//! The ABI only exists in the private memory of a wasm32 module.
#![cfg(target_arch = "wasm32")]
use serde_json::{Value, json};

mod host {
    #[link(wasm_import_module = "lavalink:plugin/1")]
    unsafe extern "C" {
        pub fn take(ptr: *mut u8, capacity: usize) -> i32;
        pub fn give(ptr: *const u8, len: usize) -> i32;
        pub fn http() -> i32;
        pub fn config() -> i32;
        pub fn cache() -> i32;
        pub fn log();
        pub fn clock() -> i64;
        pub fn random() -> i64;
    }
}

fn receive() -> Option<Vec<u8>> {
    // A zero capacity asks for the length, without dereferencing the address.
    let len = unsafe { host::take(std::ptr::null_mut(), 0) };
    if !(0..=1 << 20).contains(&len) {
        return None;
    }
    let mut bytes = vec![0; len as usize];
    // The host writes at most the announced capacity, before the call returns.
    (unsafe { host::take(bytes.as_mut_ptr(), bytes.len()) } == len).then_some(bytes)
}

fn deposit(bytes: &[u8]) -> bool {
    // The slice stays valid during the synchronous copy and its address is not kept.
    unsafe { host::give(bytes.as_ptr(), bytes.len()) == 0 }
}

fn send(value: &Value) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| deposit(&bytes))
}

fn message() -> Option<Value> {
    serde_json::from_slice(&receive()?).ok()
}

pub fn config() -> Option<Value> {
    // The imports without a pointer exchange their data through take and give only.
    (unsafe { host::config() } == 0).then(message).flatten()
}

pub fn cache(key: &str, value: Option<&str>) -> Option<String> {
    if !send(&json!({"key":key, "value":value})) || unsafe { host::cache() } != 0 {
        return None;
    }
    message()?.as_str().map(str::to_owned)
}

pub fn http(request: &Value) -> Option<(u16, Vec<u8>)> {
    if !send(request) {
        return None;
    }
    let status = u16::try_from(unsafe { host::http() }).ok()?;
    Some((status, receive()?))
}

/// A line of UTF-8 text of 1 to 256 bytes. Never log a secret.
pub fn log(text: &str) {
    if deposit(text.as_bytes()) {
        unsafe { host::log() }
    }
}

pub fn clock() -> i64 {
    unsafe { host::clock() }
}

pub fn random() -> u64 {
    unsafe { host::random() as u64 }
}

#[doc(hidden)]
pub fn run(handler: fn(Value) -> Value) {
    if let Some(input) = message() {
        send(&handler(input));
    }
}

// This module provides a single definition of each symbol, without argument or result.
#[macro_export]
macro_rules! plugin {
    () => {
        mod exports {
            #[unsafe(no_mangle)]
            pub extern "C" fn describe() {
                $crate::run(|_| super::describe());
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn load() {
                $crate::run(super::load);
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn open() {
                $crate::run(super::open);
            }
        }
    };
}
