//! `browser ...`: page tabs, with document tabs accepted for zoom, and the
//! notes the user sends from pages.
pub use sheprd_control_protocol::Placement;

use super::{Args, CliError, ZoomChange};
use sheprd_control_protocol::protocol::{MAX_WAIT_SECONDS, tabs::PAGE_WAIT_SECONDS};
use std::ffi::OsString;

/// `sheprd browser ...`, answered by the running app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserCommand {
    Open {
        /// A web address or a local file, told apart when it runs.
        target: String,
        workspace: Option<String>,
        /// `--focus`: switch the window to the tab. Without it the tab is
        /// added in the background.
        focus: bool,
        /// `--beside` or `--tab`; otherwise chosen by what the page is.
        placement: Option<Placement>,
    },
    Reload,
    /// Waits up to `wait` seconds for notes; zero only checks.
    Feedback {
        wait: u64,
    },
    Skill,
    /// Prints the explainer kit's example page.
    Example,
    Help,
    List,
    Close {
        id: u64,
    },
    Navigate {
        id: u64,
        url: String,
    },
    Back {
        id: u64,
    },
    Forward {
        id: u64,
    },
    /// `focus`, from `--focus`, shows the tab first.
    Text {
        id: u64,
        focus: bool,
    },
    /// Runs a script in the page, waiting up to `wait` seconds for it.
    Eval {
        id: u64,
        script: ScriptSource,
        wait: u64,
    },
    Logs {
        id: u64,
        clear: bool,
    },
    /// Forgets what WebKit keeps for the page's site.
    ClearData {
        id: u64,
    },
    /// `focus`, from `--focus`, shows the tab first; without it only a
    /// page on screen can be pictured.
    Screenshot {
        id: u64,
        path: std::path::PathBuf,
        focus: bool,
    },
    Zoom {
        id: u64,
        change: ZoomChange,
    },
}

/// Where `browser eval` takes its script from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptSource {
    Inline(String),
    /// `-`: read when the command runs, not while parsing.
    Stdin,
}

/// `browser eval TAB [--wait SECONDS] SCRIPT|-`.
fn eval(mut args: impl Iterator<Item = OsString>) -> Result<BrowserCommand, CliError> {
    let id = tab_id(args.next())?;
    let (mut script, mut wait) = (None, PAGE_WAIT_SECONDS);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(BrowserCommand::Help),
            Some("--wait") => {
                wait = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u64>().ok())
                    .filter(|seconds| (1..=MAX_WAIT_SECONDS).contains(seconds))
                    .ok_or(CliError::InvalidWait)?;
            }
            Some("-") if script.is_none() => script = Some(ScriptSource::Stdin),
            _ if script.is_none() => script = Some(ScriptSource::Inline(utf8(arg)?)),
            _ => return Err(CliError::UnexpectedArgument(arg)),
        }
    }
    let script = script.ok_or(CliError::MissingArgument {
        command: "browser eval",
        what: "SCRIPT (or - to read it from standard input)",
    })?;
    Ok(BrowserCommand::Eval { id, script, wait })
}

fn utf8(value: OsString) -> Result<String, CliError> {
    value
        .into_string()
        .map_err(CliError::InvalidBrowserEncoding)
}

fn tab_id(value: Option<OsString>) -> Result<u64, CliError> {
    value
        .as_ref()
        .and_then(|value| value.to_str()?.parse().ok())
        .ok_or(CliError::InvalidValue("TAB (an ID from `browser list`)"))
}

/// `+`, `-`, `reset`, or a percent such as `125` or `125%`.
fn zoom_change(value: Option<OsString>) -> Result<ZoomChange, CliError> {
    let value = value.ok_or(CliError::MissingArgument {
        command: "browser zoom",
        what: "+|-|reset|PERCENT",
    })?;
    Ok(match value.to_str() {
        Some("+" | "in") => ZoomChange::In,
        Some("-" | "out") => ZoomChange::Out,
        Some("reset") => ZoomChange::Reset,
        percent => ZoomChange::Percent {
            percent: percent
                .map(|text| text.strip_suffix('%').unwrap_or(text))
                .and_then(|text| text.parse().ok())
                .filter(|percent| crate::browser::Zoom::try_from(*percent).is_ok())
                .ok_or(CliError::InvalidValue("PERCENT (50-300)"))?,
        },
    })
}

/// Takes `--focus` and `--no-focus`, the default, from a page command's
/// arguments, wherever they are, leaving the rest in order.
fn focus_flag(args: impl Iterator<Item = OsString>) -> (bool, std::vec::IntoIter<OsString>) {
    let mut focus = false;
    let rest: Vec<OsString> = args
        .filter(|arg| match arg.to_str() {
            Some("--focus") => {
                focus = true;
                false
            }
            Some("--no-focus") => {
                focus = false;
                false
            }
            _ => true,
        })
        .collect();
    (focus, rest.into_iter())
}

/// The rest of a command that takes no more arguments.
fn none_left(
    command: BrowserCommand,
    mut args: impl Iterator<Item = OsString>,
) -> Result<BrowserCommand, CliError> {
    match args.next() {
        None => Ok(command),
        Some(extra) if extra == "--help" || extra == "-h" => Ok(BrowserCommand::Help),
        Some(extra) => Err(CliError::UnexpectedArgument(extra)),
    }
}

pub(super) fn parse(args: &mut Args) -> Result<BrowserCommand, CliError> {
    let mut args = args.take_all();
    let command = args.next().ok_or(CliError::MissingBrowserCommand)?;
    match command.to_str() {
        Some("--help" | "-h") => return Ok(BrowserCommand::Help),
        Some("skill") => return none_left(BrowserCommand::Skill, args),
        Some("example") => return none_left(BrowserCommand::Example, args),
        Some("reload") => return none_left(BrowserCommand::Reload, args),
        Some("list") => return none_left(BrowserCommand::List, args),
        Some(verb @ ("close" | "back" | "forward" | "clear-data")) => {
            let id = tab_id(args.next())?;
            let command = match verb {
                "close" => BrowserCommand::Close { id },
                "back" => BrowserCommand::Back { id },
                "forward" => BrowserCommand::Forward { id },
                _ => BrowserCommand::ClearData { id },
            };
            return none_left(command, args);
        }
        Some("text") => {
            let (focus, mut args) = focus_flag(args);
            let id = tab_id(args.next())?;
            return none_left(BrowserCommand::Text { id, focus }, args);
        }
        Some("eval") => return eval(args),
        Some("logs") => {
            let id = tab_id(args.next())?;
            let mut clear = false;
            for arg in args {
                match arg.to_str() {
                    Some("--help" | "-h") => return Ok(BrowserCommand::Help),
                    Some("--clear") => clear = true,
                    _ => return Err(CliError::UnexpectedArgument(arg)),
                }
            }
            return Ok(BrowserCommand::Logs { id, clear });
        }
        Some("navigate") => {
        let id = tab_id(args.next())?;
        let url = utf8(args.next().ok_or(CliError::MissingUrl)?)?;
        return none_left(BrowserCommand::Navigate { id, url }, args);
    }
        Some("zoom") => {
            let id = tab_id(args.next())?;
            let change = zoom_change(args.next())?;
            return none_left(BrowserCommand::Zoom { id, change }, args);
        }
        Some("screenshot") => {
            let (focus, mut args) = focus_flag(args);
            let id = tab_id(args.next())?;
            let path = args.next().ok_or(CliError::MissingArgument {
                command: "browser screenshot",
                what: "PATH",
            })?;
            return none_left(
                BrowserCommand::Screenshot {
                    id,
                    path: path.into(),
                    focus,
                },
                args,
            );
        }
        Some("feedback") => {
            let mut wait = 0;
            while let Some(arg) = args.next() {
                match arg.to_str() {
                    Some("--help" | "-h") => return Ok(BrowserCommand::Help),
                    Some("--wait") => {
                        wait = args
                            .next()
                            .and_then(|value| value.to_str()?.parse::<u64>().ok())
                            .filter(|seconds| *seconds > 0)
                            .ok_or(CliError::InvalidWait)?;
                    }
                    _ => return Err(CliError::UnexpectedArgument(arg)),
                }
            }
            return Ok(BrowserCommand::Feedback { wait });
        }
        Some("open") => {}
        _ => return Err(CliError::UnknownBrowserCommand(command)),
    }
    // In the background unless asked: the user may be typing elsewhere.
    let (mut target, mut workspace, mut focus) = (None, None, false);
    let mut placement = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(BrowserCommand::Help),
            Some("--focus") => focus = true,
            Some("--no-focus") => focus = false,
            Some("--beside") => placement = Some(Placement::Beside),
            Some("--tab") => placement = Some(Placement::Tab),
            Some("--workspace") => {
                let value = args
                    .next()
                    .filter(|value| {
                        !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-")
                    })
                    .ok_or(CliError::MissingWorkspace)?;
                workspace = Some(utf8(value)?);
            }
            _ if target.is_none() && !arg.as_encoded_bytes().starts_with(b"-") => {
                target = Some(utf8(arg)?);
            }
            _ => return Err(CliError::UnexpectedArgument(arg)),
        }
    }
    Ok(BrowserCommand::Open {
        target: target.ok_or(CliError::MissingUrl)?,
        workspace,
        focus,
        placement,
    })
}
