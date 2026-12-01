//! Opens external URLs and system terminals for CA trust commands.
use std::process::Command;

pub fn open_external_url(url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|error| format!("invalid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("only absolute HTTP and HTTPS URLs are allowed".into());
    }
    open::that(parsed.as_str()).map_err(|error| format!("failed to open URL: {error}"))
}

pub fn open_terminal_with_command(command: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let _ = command;
        Command::new("open")
            .args(["-a", "Terminal"])
            .status()
            .map_err(|error| format!("failed to launch Terminal: {error}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "cmd", "/K", command])
            .spawn()
            .map_err(|error| format!("failed to launch Command Prompt: {error}"))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        const TERMINALS: &[(&str, &[&str])] = &[
            ("x-terminal-emulator", &["-e"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["--execute"]),
            ("alacritty", &["-e"]),
            ("kitty", &[]),
        ];
        let script = format!("{command}; exec bash");
        for (terminal, separator) in TERMINALS {
            let mut process = Command::new(terminal);
            process.args(*separator);
            process.arg("bash").arg("-c").arg(&script);
            match process.spawn() {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("failed to launch {terminal}: {error}")),
            }
        }
        Err("no supported terminal emulator found".into())
    }
}
