//! Plain terminal output for the command line and for commands run outside the TUI.
//!
//! Only the terminal's own ANSI colors are used, so output follows the user's
//! terminal theme. `NO_COLOR` and non-terminal output disable color entirely.
use anyhow::{Result, bail};
use std::io::{IsTerminal, Write};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Bold,
    Dim,
    Green,
    Red,
    Yellow,
    Blue,
    Magenta,
}

/// Respect <https://no-color.org> in both the CLI and the TUI.
pub fn color_disabled_by_env() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

fn colors_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| !color_disabled_by_env() && std::io::stdout().is_terminal())
}

pub fn paint(text: &str, tone: Tone) -> String {
    if !colors_enabled() {
        return text.to_string();
    }
    let code = match tone {
        Tone::Bold => "1",
        Tone::Dim => "2",
        Tone::Green => "32",
        Tone::Red => "31",
        Tone::Yellow => "33",
        Tone::Blue => "34",
        Tone::Magenta => "35",
    };
    format!("\x1b[{code}m{text}\x1b[0m")
}

/// Announce a step and the exact command line it runs.
pub fn header(title: &str, command: &str) {
    println!();
    println!("{} {}", paint("▶", Tone::Blue), paint(title, Tone::Bold));
    if !command.is_empty() {
        println!("  {}", paint(&format!("$ {command}"), Tone::Dim));
    }
    println!();
}

pub fn success(message: &str) {
    println!("{} {message}", paint("✓", Tone::Green));
}

pub fn warn(message: &str) {
    eprintln!("{} {message}", paint("!", Tone::Yellow));
}

pub fn error(message: &str) {
    eprintln!("{} {message}", paint("✗", Tone::Red));
}

pub fn info(message: &str) {
    println!("{} {message}", paint("·", Tone::Blue));
}

fn read_answer(prompt: &str) -> Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        bail!("Input closed; nothing was changed by this step");
    }
    Ok(Some(line.trim().to_string()))
}

/// Ask a yes/no question. Without a terminal, `non_interactive` decides; None refuses.
pub fn confirm(question: &str, default_yes: bool, non_interactive: Option<bool>) -> Result<bool> {
    let choices = if default_yes { "[Y/n]" } else { "[y/N]" };
    let prompt = format!(
        "{} {question} {} ",
        paint("?", Tone::Magenta),
        paint(choices, Tone::Dim)
    );
    match read_answer(&prompt)? {
        Some(answer) => Ok(match answer.to_lowercase().as_str() {
            "" => default_yes,
            "y" | "yes" | "д" | "да" => true,
            _ => false,
        }),
        None => match non_interactive {
            Some(answer) => Ok(answer),
            None => bail!("'{question}' needs an answer; pass --yes to confirm non-interactively"),
        },
    }
}

/// Ask for a line of text, keeping `default` when the answer is empty.
pub fn ask_line(question: &str, default: &str) -> Result<String> {
    let prompt = format!(
        "{} {question}\n  {} ",
        paint("?", Tone::Magenta),
        paint(&format!("[{default}]"), Tone::Dim)
    );
    Ok(match read_answer(&prompt)? {
        Some(answer) if !answer.is_empty() => answer,
        _ => default.to_string(),
    })
}

/// Pause so output stays readable before the TUI redraws over it.
pub fn wait_enter() -> Result<()> {
    if std::io::stdin().is_terminal() {
        let _ = read_answer(&paint("Press Enter to return to Flaker…", Tone::Yellow))?;
    }
    Ok(())
}
