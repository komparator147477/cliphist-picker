//! cliphist-picker: a fast clipboard history picker for Hyprland.
//!
//! This is the client: `cliphist-picker [toggle|show|hide|agent]` sends a
//! command to the `cliphist-pickerd` daemon over a unix socket, and starts the
//! daemon if it isn't running. It deliberately doesn't link GTK, so it starts
//! in ~1 ms. `cliphist-picker push` stores a command for the Agent tab.

#[allow(dead_code)] // the daemon uses the rest
mod agent;
mod ipc;

use std::io::{IsTerminal, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
usage: cliphist-picker [toggle|show|hide]   open or close the picker
       cliphist-picker agent                open the picker on the Agent tab
       cliphist-picker push [--note TEXT] [--cwd DIR] < command
                                            add a command to the Agent tab";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map_or("toggle", String::as_str);
    match cmd {
        "toggle" | "show" | "hide" | "agent" => client(cmd),
        "push" => match push(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("cliphist-picker push: {e:#}");
                ExitCode::FAILURE
            }
        },
        "-h" | "--help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("cliphist-picker: unknown command {other:?}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn push(args: &[String]) -> anyhow::Result<()> {
    let mut note = String::new();
    let mut cwd = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--note" => note = value()?,
            "--cwd" => cwd = Some(value()?),
            other => anyhow::bail!("unknown argument {other:?}\n{USAGE}"),
        }
    }
    let cwd = match cwd {
        Some(dir) => dir,
        None => std::env::current_dir()?.display().to_string(),
    };

    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        anyhow::bail!("give the command on stdin\n{USAGE}");
    }
    let mut cmd = String::new();
    stdin.read_to_string(&mut cmd)?;
    let cmd = cmd.strip_suffix('\n').unwrap_or(&cmd);
    if cmd.trim().is_empty() {
        anyhow::bail!("the command on stdin is empty");
    }

    let entry = agent::push(cmd, note.trim(), &cwd)?;
    println!("Added to the Agent tab: {}", entry.label());
    notify(if entry.note.is_empty() {
        entry.label()
    } else {
        entry.note
    });
    Ok(())
}

/// Best effort desktop notification; notification daemons may parse markup.
fn notify(body: String) {
    let body = body
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let _ = Command::new("notify-send")
        .args(["-a", "cliphist-picker", "Agent command", &body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn client(cmd: &str) -> ExitCode {
    if let Ok(mut stream) = UnixStream::connect(ipc::socket_path())
        && stream.write_all(format!("{cmd}\n").as_bytes()).is_ok()
    {
        return ExitCode::SUCCESS;
    }
    if cmd == "hide" {
        return ExitCode::SUCCESS;
    }
    // No daemon (or a stale socket): start one that shows itself right away.
    let flag = if cmd == "agent" {
        "--show-agent"
    } else {
        "--show"
    };
    match spawn_daemon(flag) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cliphist-picker: failed to start cliphist-pickerd: {e}");
            ExitCode::FAILURE
        }
    }
}

fn spawn_daemon(flag: &str) -> std::io::Result<()> {
    let exe = std::env::current_exe()?.with_file_name("cliphist-pickerd");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ipc::runtime_dir().join("cliphist-picker.log"))?;
    Command::new(exe)
        .arg(flag)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .process_group(0)
        .spawn()?;
    Ok(())
}
