//! `dq-tui` — terminal code editor for Disk Query (`dq`), heavily inspired by `letstri/druk`.
//!
//! Module layout:
//! - [`types`]  — shared contract types.
//! - [`core`]   — domain + I/O: CLI, config, sessions, review store, fs, git, diff,
//!   search, clipboard, key chords, extensions, LSP. Depends on `types` only.
//! - [`editor`] — text engine: document + undo, vim, highlighting, folds, view
//!   building, markdown. Depends on `types` only.
//! - [`ui`]     — pure Ratatui rendering of a `RenderState`, themes, icons. Depends on
//!   `types` only. No I/O, no app state.
//! - [`app`]    — state machine, event loop, keymap, commands, wiring. Depends on all.
//!
//! Dependency direction is one-way: `core`, `editor`, `ui` never import `app` or each
//! other.

pub mod app;
pub mod core;
pub mod editor;
pub mod types;
pub mod ui;

/// Shared CLI entry point used by both `dq tui` and the standalone `dq-tui` binary.
///
/// Returns a POSIX exit code (`0` on success, `1` on error).
pub fn run_cli(args: &[String]) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            eprintln!("dq-tui: {err}");
            return 1;
        }
    };

    match core::cli::parse_args(args, &cwd) {
        Ok(types::CliCommand::Help) => {
            print!("{}", core::cli::HELP);
            0
        }
        Ok(types::CliCommand::Version) => {
            println!("{}", types::VERSION);
            0
        }
        Ok(types::CliCommand::Update) => {
            print!("{}", core::cli::update_instructions());
            0
        }
        Ok(types::CliCommand::Open { target, mode }) => match app::run(target, mode) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("dq-tui: {err:#}");
                1
            }
        },
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}
