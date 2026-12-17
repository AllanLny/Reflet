//! Local controller monitor.
//!
//! On macOS this uses the same dedicated IOHID service as the stream session.
//! It prints only transitions, so an idle controller should remain at
//! `buttons=0x0` with centered sticks.

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() {
    use reflet_media::input::ControllerService;
    use std::time::Duration;

    let service = ControllerService::start().expect("controller service");
    println!("active={:?}", service.active_name());
    for _ in 0..300 {
        for event in service.take_events() {
            let state = event.state;
            println!(
                "buttons={:#x} sticks=({},{})({},{}) triggers=({},{})",
                state.buttons,
                state.left_x,
                state.left_y,
                state.right_x,
                state.right_y,
                state.l2,
                state.r2
            );
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() {
    use reflet_media::input::GamepadInput;
    use std::time::Duration;

    let mut input = GamepadInput::new().expect("no controller backend");
    println!("active={:?}", input.active_name());
    let mut last = String::new();
    for _ in 0..300 {
        let state = input.poll();
        let line = format!(
            "buttons={:#x} sticks=({},{})({},{}) triggers=({},{})",
            state.buttons,
            state.left_x,
            state.left_y,
            state.right_x,
            state.right_y,
            state.l2,
            state.r2
        );
        if line != last {
            println!("{line}");
            last = line;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}
