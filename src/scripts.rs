use std::process::Stdio;

use tokio::process::Command;

use crate::theme::expand_tilde;

/// Spawns an external command detached and reaps it asynchronously to prevent zombie processes.
pub fn spawn_detached(program: &str, args: &[String]) {
    let expanded = expand_tilde(program);
    let mut cmd = Command::new(&expanded);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
        Err(err) => {
            log::warn!("failed to spawn `{expanded}`: {err}");
        }
    }
}

/// Returns `true` if any trimmed line of `makoctl mode` output equals `"do-not-disturb"`.
pub fn parse_makoctl_dnd(stdout: &str) -> bool {
    stdout.lines().any(|line| line.trim() == "do-not-disturb")
}

/// Queries `makoctl mode` for the current Do Not Disturb state.
///
/// Returns `false` if `makoctl` is missing, fails to spawn, or exits non-zero.
pub async fn query_dnd_state() -> bool {
    let output = match Command::new("makoctl")
        .arg("mode")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            log::debug!("makoctl not found; assuming DND inactive");
            return false;
        }
        Err(err) => {
            log::warn!("failed to run `makoctl mode`: {err}");
            return false;
        }
    };

    if !output.status.success() {
        log::debug!("`makoctl mode` exited with status {}", output.status);
        return false;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_makoctl_dnd(&stdout)
}

/// Toggles `do-not-disturb` via `makoctl mode -t do-not-disturb` and re-queries the active state.
pub async fn toggle_dnd() -> bool {
    match Command::new("makoctl")
        .args(["mode", "-t", "do-not-disturb"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
    {
        Ok(status) if status.success() => {}
        Ok(status) => {
            log::warn!("`makoctl mode -t do-not-disturb` exited with status {status}");
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            log::debug!("makoctl not found; cannot toggle DND");
            return false;
        }
        Err(err) => {
            log::warn!("failed to run `makoctl mode -t do-not-disturb`: {err}");
            return false;
        }
    }

    query_dnd_state().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_makoctl_dnd_detects_exact_trimmed_mode_line() {
        assert!(parse_makoctl_dnd("default\ndo-not-disturb\n"));
        assert!(parse_makoctl_dnd("  do-not-disturb  \r\n"));
        assert!(parse_makoctl_dnd("do-not-disturb"));
        assert!(!parse_makoctl_dnd("default\n"));
        assert!(!parse_makoctl_dnd(""));
        assert!(!parse_makoctl_dnd("   \n\t\n"));
        assert!(!parse_makoctl_dnd("do-not-disturb-extra\n"));
        assert!(!parse_makoctl_dnd("prefix-do-not-disturb\n"));
    }
}
