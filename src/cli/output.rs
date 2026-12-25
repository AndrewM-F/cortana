//! Quiet handling of a reader that closes standard output early.

use std::any::Any;

/// Exit status a shell reports for a program ended by SIGPIPE.
const CLOSED_OUTPUT_EXIT_CODE: u8 = 141;

/// Run a command whose reader may stop early, as in `cortana search … | head`.
/// `println!` panics when that happens; end the command the way other
/// command-line tools do instead of reporting a crash. The panic still unwinds,
/// so locks, temporary files and child processes are released as usual.
pub(crate) fn ending_with_its_reader(
    command: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<std::process::ExitCode> {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if !is_closed_output(panic.payload()) {
            report(panic);
        }
    }));
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(command)) {
        Ok(result) => result.map(|()| std::process::ExitCode::SUCCESS),
        Err(panic) if is_closed_output(panic.as_ref()) => {
            Ok(std::process::ExitCode::from(CLOSED_OUTPUT_EXIT_CODE))
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn is_closed_output(panic: &(dyn Any + Send)) -> bool {
    // EPIPE, or Windows' ERROR_BROKEN_PIPE and ERROR_NO_DATA.
    let codes: &[&str] = if cfg!(windows) {
        &["(os error 109)", "(os error 232)"]
    } else {
        &["(os error 32)"]
    };
    panic.downcast_ref::<String>().is_some_and(|message| {
        message.starts_with("failed printing to stdout")
            && codes.iter().any(|code| message.ends_with(code))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closed_standard_output_ends_a_command_quietly() {
        let closed = std::io::Error::from_raw_os_error(if cfg!(windows) { 232 } else { 32 });
        let full = std::io::Error::from_raw_os_error(28);
        let message = |error: &std::io::Error| -> Box<dyn Any + Send> {
            Box::new(format!("failed printing to stdout: {error}"))
        };
        assert!(is_closed_output(message(&closed).as_ref()));
        assert!(!is_closed_output(message(&full).as_ref()));
        assert!(!is_closed_output(&format!("connector pipe: {closed}")));
        assert!(!is_closed_output(&"static panic message"));
    }
}
