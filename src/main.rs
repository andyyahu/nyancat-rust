// All FFI and unsafe code is confined to sys.rs; the compiler enforces it.
#![deny(unsafe_code)]

mod animation;
mod cli;
mod crop;
mod output;
mod render;
mod runtime;
#[allow(unsafe_code)]
mod sys;
mod telnet;
mod terminal;

use cli::{CliAction, Config, parse_args, print_usage, print_version};
use output::{EarlyEnd, Output};
use render::{BenchmarkReport, Palette, RenderState, run};
use runtime::{Loan, TerminalSession, Viewer};
use std::env;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;
use telnet::negotiate_telnet;
use terminal::{Canvas, TerminalType, detect_terminal_type};

fn main() -> ExitCode {
    // env::args() panics on arguments that are not valid UTF-8. No option or
    // value accepted here contains anything but ASCII, so convert lossily and
    // let the parser reject such an argument like any other invalid one. A
    // non-UTF-8 program path only ever appears in messages.
    let args: Vec<String> = env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let config = match parse_args(&args) {
        Ok(CliAction::Run(config)) => config,
        Ok(CliAction::Help { program }) => {
            return exit_code(print_usage(
                &program,
                io::stdout().is_terminal() && !no_color_requested(),
            ));
        }
        Ok(CliAction::Version) => return exit_code(print_version()),
        Err(error) => {
            let program = args.first().map_or("nyancat", String::as_str);
            let _ = writeln!(io::stderr(), "nyancat: {error}");
            let _ = writeln!(io::stderr(), "Try '{program} --help' for usage.");
            return ExitCode::FAILURE;
        }
    };

    // The session is over and the terminal restored once `play` returns, so
    // nothing printed from here on can vanish with the alternate screen.
    let result = play(config);
    if let Ok(Some(report)) = &result {
        let _ = writeln!(io::stderr(), "{report}");
    }
    exit_code(result)
}

/// The only place that turns an ending into an exit status.
fn exit_code<T>(result: Result<T, EarlyEnd>) -> ExitCode {
    match result {
        Ok(_) | Err(EarlyEnd::ViewerLeft) => ExitCode::SUCCESS,
        Err(EarlyEnd::Failed(error)) => {
            let _ = writeln!(io::stderr(), "nyancat: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Plays one session on the terminal behind stdout, from start to end.
fn play(mut config: Config) -> Result<Option<BenchmarkReport>, EarlyEnd> {
    if config.benchmark {
        config.delay = Duration::ZERO;
        let warning = if io::stderr().is_terminal() && !no_color_requested() {
            "\x1b[1;33mWARNING:\x1b[0m"
        } else {
            "WARNING:"
        };
        let _ = writeln!(
            io::stderr(),
            "{warning} Benchmark mode enabled. Delay set to 0ms; use --frames for a completion report."
        );
    }
    if config.telnet && !config.skip_intro {
        config.show_intro = true;
    }

    let (output, canvas, viewer, mut terminal_type) = if config.telnet {
        let mut output = Output::to_telnet_client()?;
        let client = negotiate_telnet(&mut output)?;
        let canvas = Canvas::Terminal(client.info.size.unwrap_or_default());
        (
            output,
            canvas,
            Viewer::Telnet(client.input),
            detect_terminal_type(client.info.term.as_deref(), None, canvas.size()),
        )
    } else {
        let canvas = Canvas::local();
        let [term, colorterm] = ["TERM", "COLORTERM"].map(|name| env::var(name).ok());
        (
            Output::to_terminal()?,
            canvas,
            Viewer::Local,
            detect_terminal_type(term.as_deref(), colorterm.as_deref(), canvas.size()),
        )
    };

    if config.truecolor {
        terminal_type = TerminalType::TrueColor;
    }
    // Honor NO_COLOR (https://no-color.org) outside telnet, where colour is the
    // remote client's concern rather than this process's environment.
    if !config.telnet && no_color_requested() {
        terminal_type = TerminalType::Vt220;
    }

    let palette = Palette::new(terminal_type);
    let state = RenderState::new(&config, &palette, canvas);
    // The window of a telnet client is the client's to choose and to enlarge
    // again. A crop that does not suit it is no failure of the service.
    if !config.telnet {
        state.check_crop(&RenderState::new(&Config::default(), &palette, canvas))?;
    }
    let mut session = TerminalSession::enter(output, Loan::new(&config))?;
    run(&config, state, &palette, viewer, &mut session)
}

fn no_color_requested() -> bool {
    env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}
