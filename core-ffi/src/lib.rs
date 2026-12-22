// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod audiohash;
pub mod history;
pub mod library;
pub mod playlist;

uniffi::setup_scaffolding!();

#[uniffi::export]
pub fn core_version() -> String {
    ishell_core::core_version()
}

#[derive(uniffi::Enum)]
pub enum CoreEvent {
    Pong { nonce: u64, at_unix_ms: u64 },
}

#[uniffi::export(with_foreign)]
pub trait EventListener: Send + Sync {
    fn on_event(&self, event: CoreEvent);
}

/// Synchronously delivers a `Pong` event with `nonce` to `listener`.
///
/// `Arc`, not `Box`: uniffi 0.33 only implements the FFI lift/lower traits for
/// `Arc<dyn Trait>` on foreign-implemented traits, not `Box<dyn Trait>`.
#[uniffi::export]
pub fn ping(listener: Arc<dyn EventListener>, nonce: u64) {
    let at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    listener.on_event(CoreEvent::Pong { nonce, at_unix_ms });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct RecordingListener {
        received: Arc<Mutex<Option<CoreEvent>>>,
    }

    impl EventListener for RecordingListener {
        fn on_event(&self, event: CoreEvent) {
            *self.received.lock().unwrap() = Some(event);
        }
    }

    #[test]
    fn ping_delivers_pong_with_nonce() {
        let received = Arc::new(Mutex::new(None));
        let listener: Arc<dyn EventListener> = Arc::new(RecordingListener {
            received: received.clone(),
        });

        ping(listener, 42);

        match received.lock().unwrap().take() {
            Some(CoreEvent::Pong { nonce, .. }) => assert_eq!(nonce, 42),
            None => panic!("listener did not receive an event"),
        }
    }
}
