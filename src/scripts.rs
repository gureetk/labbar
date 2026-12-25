//! Other programs that labbar runs.

use std::io::{self, ErrorKind};
use std::process::Stdio;

use tokio::process::Command;

use crate::backends::BackendError;
use crate::theme::expand_tilde;

const DND_MODE: &str = "do-not-disturb";

/// Starts a program that keeps running on its own.
pub fn spawn_detached(program: &str, args: &[String]) -> Result<(), BackendError> {
    let program = expand_tilde(program);
    let mut child = Command::new(&program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| spawn_error(&program, err))?;
    // Waiting for the exit keeps it from staying around as a zombie process.
    tokio::spawn(async move { child.wait().await });
    Ok(())
}

/// Runs a program and returns what it printed.
pub async fn output_of(program: &str, args: &[&str]) -> Result<String, BackendError> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|err| spawn_error(program, err))?;
    if !output.status.success() {
        return Err(BackendError::Command(format!(
            "{program} {} failed with {}",
            args.join(" "),
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn spawn_error(program: &str, err: io::Error) -> BackendError {
    match err.kind() {
        ErrorKind::NotFound if program.contains('/') => {
            BackendError::Unavailable(format!("{program} does not exist"))
        }
        ErrorKind::NotFound => BackendError::Unavailable(format!("{program} is not installed")),
        _ => err.into(),
    }
}

/// Asks for the password of a Wi-Fi network with `fuzzel`. Returns `None` if the user cancels.
///
/// Dropping the future closes the prompt.
pub async fn ask_password(ssid: &str) -> Result<Option<String>, BackendError> {
    let prompt = format!("Password ({ssid}): ");
    let output = Command::new("fuzzel")
        .args(["--dmenu", "--password", "--prompt", &prompt])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|err| spawn_error("fuzzel", err))?;
    let answer = String::from_utf8_lossy(&output.stdout);
    let password = answer.trim_end_matches(['\r', '\n']);
    let given = output.status.success() && !password.is_empty();
    Ok(given.then(|| password.to_owned()))
}

/// Whether mako is in Do Not Disturb mode.
pub async fn query_dnd() -> Result<bool, BackendError> {
    Ok(is_dnd_active(&output_of("makoctl", &["mode"]).await?))
}

/// Switches Do Not Disturb on or off and returns which of the two it is now.
pub async fn toggle_dnd() -> Result<bool, BackendError> {
    output_of("makoctl", &["mode", "-t", DND_MODE]).await?;
    query_dnd().await
}

/// `makoctl mode` prints one active mode per line.
fn is_dnd_active(modes: &str) -> bool {
    modes.lines().any(|mode| mode.trim() == DND_MODE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dnd_is_active_only_when_its_exact_mode_is_listed() {
        assert!(is_dnd_active("default\ndo-not-disturb\n"));
        assert!(is_dnd_active("  do-not-disturb  \r\n"));
        assert!(is_dnd_active("do-not-disturb"));
        assert!(!is_dnd_active("default\n"));
        assert!(!is_dnd_active(""));
        assert!(!is_dnd_active("do-not-disturb-extra\n"));
        assert!(!is_dnd_active("prefix-do-not-disturb\n"));
    }

    #[tokio::test]
    async fn failures_say_what_is_missing() {
        let reason = |result: Result<String, BackendError>| result.unwrap_err().reason();
        assert_eq!(
            reason(output_of("labbar-no-such-program", &[]).await),
            "labbar-no-such-program is not installed"
        );
        assert_eq!(
            reason(output_of("/no/such/script.sh", &[]).await),
            "/no/such/script.sh does not exist"
        );
        assert_eq!(output_of("echo", &["hi"]).await.unwrap(), "hi\n");
        assert!(matches!(
            output_of("false", &[]).await,
            Err(BackendError::Command(_))
        ));
        assert!(spawn_detached("/no/such/script.sh", &[]).is_err());
    }
}
