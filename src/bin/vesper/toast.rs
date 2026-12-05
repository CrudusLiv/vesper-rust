// Windows toast notifications, so things Vesper says also wait in the notification centre.
// An unpackaged app gets its name and icon on toasts from an AppUserModelId registry entry.
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_SZ, RegCloseKey, RegCreateKeyW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR};

const AUMID: &str = "Vesper.Assistant";

fn set_value(key: HKEY, name: &str, value: &str) {
    let name = HSTRING::from(name);
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes));
    }
}

fn register() {
    let path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{AUMID}"));
    let mut key = HKEY::default();
    unsafe {
        if RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), &mut key).is_err() {
            return;
        }
    }
    set_value(key, "DisplayName", "Vesper");
    let icon = crate::server::ui_dir().join("face").join("vesper.png");
    if icon.is_file() {
        set_value(key, "IconUri", &icon.to_string_lossy());
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn try_show(title: &str, body: &str) -> windows::core::Result<()> {
    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape(title),
        escape(body)
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&toast)
}

pub fn show(title: &str, body: &str) {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(register);
    if let Err(e) = try_show(title, body) {
        crate::logfile::line(&format!("toast failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_xml() {
        assert_eq!(
            super::escape(r#"a<b & "c">"#),
            "a&lt;b &amp; &quot;c&quot;&gt;"
        );
    }
}

#[cfg(test)]
mod live {
    // Pops a real toast: cargo test toast::live -- --ignored
    #[test]
    #[ignore]
    fn shows_a_toast() {
        super::register();
        super::try_show("Vesper", "Toast test: notifications work.").unwrap();
    }
}
