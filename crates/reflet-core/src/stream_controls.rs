//! Controls shared between the stream window and the session.
//!
//! The window renders the on-stream bar: the on-screen PS button, the audio
//! output picker and the controller picker. Each control is a small shared
//! handle; the session side polls or receives commands, so the UI thread never
//! touches session internals.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an on-screen button press is held before the synthetic release.
const VIRTUAL_HOLD: Duration = Duration::from_millis(120);

/// One queued on-screen button transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VirtualButtonEvent {
    button: u32,
    pressed: bool,
    at: Instant,
}

/// Injected controller buttons (the on-screen PS button).
#[derive(Clone, Default)]
pub struct VirtualInput {
    queue: Arc<Mutex<Vec<VirtualButtonEvent>>>,
    held: Arc<Mutex<u32>>,
}

impl VirtualInput {
    /// Presses `button` and schedules its release; call from the UI thread.
    pub fn press(&self, button: u32) {
        let at = Instant::now();
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        queue.push(VirtualButtonEvent {
            button,
            pressed: true,
            at,
        });
        queue.push(VirtualButtonEvent {
            button,
            pressed: false,
            at: at + VIRTUAL_HOLD,
        });
    }

    /// Applies due events and returns the held button mask; session thread.
    pub fn poll(&self, now: Instant) -> u32 {
        let Ok(mut held) = self.held.lock() else {
            return 0;
        };
        let Ok(mut queue) = self.queue.lock() else {
            return *held;
        };
        let mut due = 0;
        while due < queue.len() && queue[due].at <= now {
            let event = queue[due];
            if event.pressed {
                *held |= event.button;
            } else {
                *held &= !event.button;
            }
            due += 1;
        }
        queue.drain(..due);
        *held
    }
}

/// Audio output device commands from the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCommand {
    /// Switch the output device; the system default when the name is empty.
    SetDevice(String),
}

/// Handle used by the window to switch the audio output device.
#[derive(Clone)]
pub struct AudioControl {
    sender: Arc<Mutex<mpsc::Sender<AudioCommand>>>,
}

impl AudioControl {
    /// Creates the control and its receiving end for the audio worker.
    pub fn channel() -> (Self, mpsc::Receiver<AudioCommand>) {
        let (sender, receiver) = mpsc::channel();
        (
            Self {
                sender: Arc::new(Mutex::new(sender)),
            },
            receiver,
        )
    }

    /// Selects the output device by name; an empty name is the system default.
    pub fn set_device(&self, device: impl Into<String>) {
        if let Ok(sender) = self.sender.lock() {
            let _ = sender.send(AudioCommand::SetDevice(device.into()));
        }
    }
}

/// One controller as seen by the input service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDeviceInfo {
    /// Product name ("DualSense Wireless Controller").
    pub name: String,
    /// Transport ("USB", "Bluetooth").
    pub transport: String,
    /// Whether this device currently receives the session input.
    pub active: bool,
}

/// Shared controller picker between the window and the input service.
#[derive(Clone, Default)]
pub struct InputControl {
    devices: Arc<Mutex<Vec<InputDeviceInfo>>>,
    requested: Arc<Mutex<Option<String>>>,
}

impl InputControl {
    /// Selects the controller by product name; `None` returns to automatic
    /// selection (USB preferred).
    pub fn set_requested(&self, device: Option<String>) {
        if let Ok(mut requested) = self.requested.lock() {
            *requested = device;
        }
    }

    /// Currently requested device, if any.
    pub fn requested(&self) -> Option<String> {
        self.requested.lock().ok().and_then(|slot| slot.clone())
    }

    /// Replaces the shared device list; input service side.
    pub fn set_devices(&self, devices: Vec<InputDeviceInfo>) {
        if let Ok(mut slot) = self.devices.lock() {
            *slot = devices;
        }
    }

    /// Snapshot of the known controllers; window side.
    pub fn devices(&self) -> Vec<InputDeviceInfo> {
        self.devices
            .lock()
            .map(|slot| slot.clone())
            .unwrap_or_default()
    }
}

/// Every window-driven control handle for one stream session.
#[derive(Clone)]
pub struct StreamControls {
    /// On-screen PS button.
    pub buttons: VirtualInput,
    /// Audio output picker.
    pub audio: AudioControl,
    /// Controller picker.
    pub input: InputControl,
}

impl StreamControls {
    /// Creates the shared controls and the audio command receiver for the
    /// session. All handles stay valid through clones of the returned [`Arc`].
    pub fn channel() -> (Arc<Self>, mpsc::Receiver<AudioCommand>) {
        let (audio, receiver) = AudioControl::channel();
        (
            Arc::new(Self {
                buttons: VirtualInput::default(),
                audio,
                input: InputControl::default(),
            }),
            receiver,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_holds_then_releases_the_button() {
        let buttons = VirtualInput::default();
        let pressed = crate::feedback::PS;
        buttons.press(pressed);
        let start = Instant::now();
        assert_eq!(buttons.poll(start), pressed, "press applies immediately");
        assert_eq!(buttons.poll(start + Duration::from_millis(60)), pressed);
        assert_eq!(
            buttons.poll(start + Duration::from_millis(121)),
            0,
            "release applies after the hold window"
        );
    }

    #[test]
    fn audio_command_reaches_the_receiver() {
        let (control, receiver) = AudioControl::channel();
        control.set_device("External Headphones");
        match receiver.try_recv() {
            Ok(AudioCommand::SetDevice(device)) => {
                assert_eq!(device, "External Headphones")
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
