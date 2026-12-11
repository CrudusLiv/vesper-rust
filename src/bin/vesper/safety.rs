// What Vesper's tools must never touch, in one place so every rule has a test. When unsure, don't.
use std::path::Path;

// Apps whose windows are never read or acted on (and whose titles the activity log drops).
pub const PASSWORD_MANAGERS: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
];
// Windows' own security surfaces, plus Vesper itself (reading her own window loops back on her).
const SYSTEM_EXES: &[&str] = &[
    "consent.exe",
    "credentialuibroker.exe",
    "lockapp.exe",
    "logonui.exe",
    "vesper.exe",
];

// An app we couldn't identify (often elevated) counts as off limits: the list can't apply to it.
pub fn hands_off(exe: &str) -> bool {
    let exe = exe.to_lowercase();
    exe.is_empty()
        || PASSWORD_MANAGERS.contains(&exe.as_str())
        || SYSTEM_EXES.contains(&exe.as_str())
}

// Private-browsing windows are never read, acted on or logged. Chrome Incognito doesn't mark its
// title; add chrome.exe to PASSWORD_MANAGERS if that matters.
const PRIVATE_MARKERS: &[&str] = &["inprivate", "private browsing"];

pub fn private_title(title: &str) -> bool {
    let lower = title.to_lowercase();
    PRIVATE_MARKERS.iter().any(|m| lower.contains(m))
}

// Windows where typing or clicking runs commands (shells, the Run dialog's host, registry and
// management consoles, interpreters, ssh): reading them is fine, but what the brain reads on a
// page could talk it into acting. A denylist: editors with a built-in terminal (VS Code) are not
// on it, and the ambient agent asks before every act tool anyway.
const SHELLS: &[&str] = &[
    "explorer.exe",
    "regedit.exe",
    "mmc.exe",
    "taskmgr.exe",
    "ssh.exe",
    "python.exe",
    "pythonw.exe",
    "node.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "windowsterminal.exe",
    "wt.exe",
    "conhost.exe",
    "openconsole.exe",
    "bash.exe",
    "wsl.exe",
    "mintty.exe",
];

pub fn input_off(exe: &str) -> bool {
    SHELLS.contains(&exe.to_lowercase().as_str())
}

// Buttons that delete, pay, send or sign out: clicking one needs the user's yes, even when the
// brain was only asked to "show" it. Single words and short phrases, matched on whole words.
const RISKY: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "destroy",
    "wipe",
    "reset",
    "deactivate",
    "uninstall",
    "install",
    "allow",
    "run",
    "grant",
    "discard",
    "format",
    "revoke",
    "publish",
    "unsubscribe",
    "pay",
    "purchase",
    "buy",
    "checkout",
    "send",
    "transfer",
    "withdraw",
    "logout",
    "sign out",
    "log out",
    "place order",
    "close account",
    "cancel subscription",
    "cancel membership",
    "confirm payment",
    "empty trash",
    "empty recycle bin",
];

// Which risky action a button label names, if any ("Delete post" -> "delete").
pub fn risky_click(label: &str) -> Option<&'static str> {
    let words: Vec<String> = label
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let padded = format!(" {} ", words.join(" "));
    RISKY
        .iter()
        .find(|phrase| padded.contains(&format!(" {phrase} ")))
        .copied()
}

// Folders holding keys, tokens or logins.
const SECRET_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".azure", ".kube"];
// Files by name.
const SECRET_FILES: &[&str] = &[
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "login data",
    "cookies",
    "web data",
    "logins.json",
    "key4.db",
    "cookies.sqlite",
];
const SECRET_EXTS: &[&str] = &["pem", "p12", "pfx", "key", "keystore", "jks"];
// Windows' own credential stores, as path fragments.
const SECRET_PATHS: &[&str] = &[
    "/appdata/roaming/microsoft/credentials",
    "/appdata/roaming/microsoft/protect",
    "/appdata/roaming/microsoft/crypto",
    "/appdata/local/microsoft/credentials",
];

// True if reading this path could leak a password, key, token or login session. Checks where a
// link really leads too, so a harmless-looking shortcut into ~/.ssh is caught.
pub fn is_secret(path: &Path) -> bool {
    let real = std::fs::canonicalize(path).ok();
    [Some(path), real.as_deref()]
        .into_iter()
        .flatten()
        .any(secret_text)
}

fn secret_text(path: &Path) -> bool {
    let flat = path
        .to_string_lossy()
        .replace('\\', "/")
        .replace("//?/", "")
        .to_lowercase();
    let name = flat.rsplit('/').next().unwrap_or("");
    flat.split('/').any(|p| SECRET_DIRS.contains(&p))
        || SECRET_FILES.contains(&name)
        || name == ".env"
        || name.starts_with(".env.")
        || name
            .rsplit_once('.')
            .is_some_and(|(_, e)| SECRET_EXTS.contains(&e))
        || SECRET_PATHS.iter().any(|p| flat.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_found_by_folder_name_extension_and_store() {
        for p in [
            r"C:\Users\a\.ssh\config",
            r"C:\Users\a\.aws\credentials",
            r"C:\Users\a\proj\.env",
            r"C:\Users\a\proj\.env.local",
            r"C:\Users\a\cert.PEM",
            r"C:\Users\a\.git-credentials",
            r"C:\Users\a\AppData\Local\Google\Chrome\User Data\Default\Login Data",
            r"C:\Users\a\AppData\Roaming\Microsoft\Credentials\ABC",
            r"C:\Users\a\AppData\Roaming\Mozilla\Firefox\Profiles\x\key4.db",
        ] {
            assert!(is_secret(Path::new(p)), "{p}");
        }
        for p in [
            r"C:\Users\a\notes\readme.md",
            r"C:\Users\a\proj\environment.md",
            r"C:\Users\a\keys.txt",
        ] {
            assert!(!is_secret(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn risky_buttons_match_whole_words_in_any_case() {
        assert_eq!(risky_click("Delete post"), Some("delete"));
        assert_eq!(risky_click("SEND"), Some("send"));
        assert_eq!(risky_click("Sign out"), Some("sign out"));
        assert_eq!(risky_click("Confirm payment"), Some("confirm payment"));
        for safe in ["Save", "Sender", "Resend later", "Open", "Place your order"] {
            assert_eq!(risky_click(safe), None, "{safe}");
        }
    }

    #[test]
    fn hands_off_covers_password_managers_and_security_surfaces() {
        for exe in ["KeePassXC.exe", "consent.exe", "vesper.exe", "LockApp.exe"] {
            assert!(hands_off(exe), "{exe}");
        }
        assert!(!hands_off("notepad.exe"));
        // An app we couldn't identify is refused too.
        assert!(hands_off(""));
    }

    #[test]
    fn terminals_refuse_input_but_not_reading() {
        for exe in [
            "PowerShell.exe",
            "cmd.exe",
            "WindowsTerminal.exe",
            "pwsh.exe",
        ] {
            assert!(input_off(exe), "{exe}");
            assert!(!hands_off(exe), "{exe} can still be read");
        }
        assert!(!input_off("notepad.exe"));
        for exe in ["explorer.exe", "regedit.exe", "Python.exe", "ssh.exe"] {
            assert!(input_off(exe), "{exe}");
        }
    }

    #[test]
    fn private_windows_are_recognised() {
        assert!(private_title("Bing - InPrivate - Microsoft Edge"));
        assert!(private_title("Mozilla Firefox Private Browsing"));
        assert!(!private_title("Private notes - Notepad"));
    }
}
