use tokio::process::Command;

/// Supported terminal interpreters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    /// PowerShell 7 or newer.
    Pwsh,
    /// Windows PowerShell.
    PowerShell,
    /// Windows command processor.
    Cmd,
    /// GNU Bash.
    Bash,
    /// Z shell.
    Zsh,
    /// POSIX shell.
    Sh,
}

impl Shell {
    /// Executable name used in the tool description and result.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pwsh => "pwsh",
            Self::PowerShell => "powershell",
            Self::Cmd => "cmd",
            Self::Sh => "sh",
            Self::Bash => "bash",
            Self::Zsh => "zsh",
        }
    }

    pub(super) fn detect() -> Self {
        Self::select(|shell| {
            let exe = format!("{}{}", shell.name(), std::env::consts::EXE_SUFFIX);
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .any(|dir| dir.is_absolute() && dir.join(&exe).is_file())
        })
    }

    pub(super) fn select(available: impl Fn(Self) -> bool) -> Self {
        if cfg!(windows) {
            if available(Self::Pwsh) {
                Self::Pwsh
            } else if available(Self::PowerShell) {
                Self::PowerShell
            } else {
                Self::Cmd
            }
        } else {
            let preferred = if cfg!(target_os = "macos") {
                Self::Zsh
            } else {
                Self::Bash
            };
            if available(preferred) {
                preferred
            } else {
                Self::Sh
            }
        }
    }

    pub(super) fn command(self, script: &str) -> Command {
        let mut cmd = Command::new(self.name());
        match self {
            Self::Pwsh | Self::PowerShell => {
                cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                    .arg(format!("[Console]::OutputEncoding = $OutputEncoding = [Text.UTF8Encoding]::new($false)\n{script}\nif (!$?) {{ if ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 1 }} }}"));
            }
            Self::Cmd => {
                cmd.args(["/D", "/S", "/C"]);
                #[cfg(windows)]
                cmd.raw_arg(format!("\"{script}\""));
                #[cfg(not(windows))]
                cmd.arg(script);
            }
            _ => {
                cmd.arg("-c").arg(script);
            }
        }
        cmd
    }
}
