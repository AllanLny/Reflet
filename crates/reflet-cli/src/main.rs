//! Headless entry point for diagnostics and CI checks.
fn main() {
    if std::env::args().any(|argument| argument == "doctor") {
        let args: Vec<String> = std::env::args().collect();
        let strict = args.iter().any(|argument| argument == "--strict");
        let all = args.iter().any(|argument| argument == "--all");
        let mut selected = false;
        let mut failed = false;
        if all || args.iter().any(|argument| argument == "--decoder") {
            selected = true;
            if let Err(error) = reflet_session::diagnostics::decoder() {
                eprintln!("doctor decoder: {error}");
                failed = true;
            }
        }
        if all || args.iter().any(|argument| argument == "--audio") {
            selected = true;
            if let Err(error) = reflet_session::diagnostics::audio() {
                eprintln!("doctor audio: {error}");
                failed = true;
            }
        }
        if all || args.iter().any(|argument| argument == "--controllers") {
            selected = true;
            match reflet_session::diagnostics::controllers() {
                Ok(found) => {
                    if strict && !found {
                        eprintln!("doctor controllers: no controller detected");
                        failed = true;
                    }
                }
                Err(error) => {
                    eprintln!("doctor controllers: {error}");
                    failed = true;
                }
            }
        }
        if !selected {
            eprintln!(
                "usage: reflet doctor [--decoder] [--audio] [--controllers] [--all] [--strict]"
            );
            std::process::exit(2);
        }
        if failed {
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn") {
        match reflet_session::psn::refresh_saved() {
            Ok(summary) => {
                println!(
                    "PSN account {} — {} console(s)",
                    summary.account_id,
                    summary.consoles.len()
                );
                for console in summary.consoles {
                    println!(
                        "  {} duid={} remote_play={}",
                        console.name, console.duid, console.remote_play_enabled
                    );
                }
            }
            Err(error) => {
                eprintln!("psn: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn-connect") {
        if let Err(error) = reflet_session::probe_psn() {
            eprintln!("psn-connect: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn-play") {
        if let Err(error) = reflet_session::run_psn_stream() {
            eprintln!("psn-play: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn-push") {
        match reflet_session::psn::refresh_credentials() {
            Ok(credentials) => {
                for attempt in 1..=5 {
                    let host =
                        reflet_psn::remote_play::push_host(&credentials.session.access_token)
                            .unwrap_or_else(|| "none".into());
                    println!("push attempt {attempt}: {host}");
                }
            }
            Err(error) => {
                eprintln!("psn-push: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn-register") {
        match reflet_session::psn::refresh_credentials() {
            Ok(credentials) => {
                let console = match credentials
                    .session
                    .consoles
                    .iter()
                    .find(|console| console.remote_play_enabled)
                    .or_else(|| credentials.session.consoles.first())
                {
                    Some(console) => console.clone(),
                    None => {
                        eprintln!("psn-register: no console on this PSN account");
                        std::process::exit(1);
                    }
                };
                let start = reflet_psn::remote_play::PsnStreamStart {
                    access_token: credentials.session.access_token.clone(),
                    account_id_decimal: credentials.session.account_id_decimal.clone(),
                    account_id_base64: credentials.session.account_id_base64.clone(),
                    console_duid: console.duid.clone(),
                    client_duid: credentials.client_duid.clone(),
                };
                match reflet_psn::remote_play::remote_play_data(&start) {
                    Ok(data) => {
                        let mut psn = reflet_psn::psn_session::PsnSession::new(start, data);
                        let mode = match std::env::var("REFLET_REGIST_MODE").as_deref() {
                            Ok("e4") => reflet_psn::regist::RegistrationMode::AccountIdE4,
                            Ok("40") => reflet_psn::regist::RegistrationMode::AccountId40,
                            _ => reflet_psn::regist::RegistrationMode::AccountId,
                        };
                        let input = reflet_psn::regist::RegistrationInput {
                            account_id_base64: credentials.session.account_id_base64.clone(),
                            psn: true,
                            ..reflet_psn::regist::RegistrationInput::default()
                        };
                        match psn.register(&input, mode) {
                            Ok(host) => {
                                let console_ip = psn.console_ip().to_string();
                                if let Err(error) =
                                    reflet_session::psn::save_registration(&host, &console_ip)
                                {
                                    eprintln!("psn-register: cannot save registration: {error}");
                                    std::process::exit(1);
                                }
                                println!(
                                    "PSN registration ok console={} key_type={} regist_key={} rp_key={}",
                                    host.server_nickname,
                                    host.rp_key_type,
                                    host.rp_regist_key.len(),
                                    host.rp_key.len()
                                );
                            }
                            Err(error) => {
                                eprintln!("psn-register: {error}");
                                std::process::exit(1);
                            }
                        }
                    }
                    Err(error) => {
                        eprintln!("psn-register: {error}");
                        std::process::exit(1);
                    }
                }
            }
            Err(error) => {
                eprintln!("psn-register: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().any(|argument| argument == "psn-session") {
        match reflet_session::psn::refresh_credentials() {
            Ok(credentials) => {
                let console = match credentials
                    .session
                    .consoles
                    .iter()
                    .find(|console| console.remote_play_enabled)
                    .or_else(|| credentials.session.consoles.first())
                {
                    Some(console) => console.clone(),
                    None => {
                        eprintln!("psn-session: no console on this PSN account");
                        std::process::exit(1);
                    }
                };
                println!("PSN console {} duid={}", console.name, console.duid);
                let start = reflet_psn::remote_play::PsnStreamStart {
                    access_token: credentials.session.access_token.clone(),
                    account_id_decimal: credentials.session.account_id_decimal.clone(),
                    account_id_base64: credentials.session.account_id_base64.clone(),
                    console_duid: console.duid.clone(),
                    client_duid: credentials.client_duid.clone(),
                };
                match reflet_psn::remote_play::remote_play_data(&start) {
                    Ok(data) => {
                        println!(
                            "PSN session {} ctrl={}:{} customData1=yes data1={} data2={}",
                            data.session_id,
                            data.console_ip,
                            data.ctrl_port,
                            data.data1.len(),
                            data.data2.len()
                        );
                        let session_id = data.session_id.clone();
                        drop(data);
                        reflet_psn::remote_play::delete_remote_play_session(
                            &start.access_token,
                            &session_id,
                        );
                    }
                    Err(error) => {
                        eprintln!("psn-session: {error}");
                        std::process::exit(1);
                    }
                }
            }
            Err(error) => {
                eprintln!("psn-session: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if std::env::args().any(|argument| argument == "probe") {
        if let Err(error) = reflet_session::console::probe_console() {
            eprintln!("probe: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "connect") {
        if let Err(error) = reflet_session::console::run_console_stream() {
            eprintln!("console: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|argument| argument == "stream") {
        let args: Vec<String> = std::env::args().collect();
        let headless = args.iter().any(|argument| argument == "--headless")
            || std::env::var_os("REFLET_HEADLESS").is_some();
        if headless {
            let seconds = args
                .iter()
                .position(|argument| argument == "--seconds")
                .and_then(|index| args.get(index + 1))
                .and_then(|value| value.parse::<f64>().ok())
                .unwrap_or(0.3);
            let duration = std::time::Duration::from_secs_f64(seconds.max(0.05));
            match reflet_session::run_loopback_headless(duration) {
                Ok(summary) => println!("reflet-headless: {}", summary.to_json()),
                Err(error) => {
                    eprintln!("stream: {error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        if let Err(error) = reflet_session::run_loopback_stream() {
            eprintln!("stream: {error}");
            std::process::exit(1);
        }
        return;
    }
    println!(
        "reflet {} (rust core {})",
        env!("CARGO_PKG_VERSION"),
        reflet_core::version()
    );
}
