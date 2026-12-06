//! Prints the controller state so a pad can be checked without a stream.
use reflet_media::input::GamepadInput;

fn main() {
    let Some(mut input) = GamepadInput::new() else {
        eprintln!("no gamepad backend available");
        std::process::exit(1);
    };
    if let Some(name) = input.active_name() {
        println!("input: {name}");
    }
    let mut last = reflet_core::feedback::ControllerState::default();
    loop {
        let state = input.poll();
        if state != last {
            println!(
                "buttons=0x{:05x} left=({}, {}) right=({}, {}) l2={} r2={}",
                state.buttons,
                state.left_x,
                state.left_y,
                state.right_x,
                state.right_y,
                state.l2,
                state.r2
            );
            last = state;
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}
