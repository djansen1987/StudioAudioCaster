use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostMetadata {
    pub daw: String,
    pub project: String,
}

pub fn host_metadata() -> HostMetadata {
    let executable = std::env::current_exe().ok();
    let daw = executable
        .as_deref()
        .and_then(Path::file_stem)
        .and_then(|name| name.to_str())
        .map(pretty_executable_name)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "VST3 host".into());

    let project = main_window_title()
        .as_deref()
        .and_then(extract_project_name)
        .unwrap_or_default();

    HostMetadata { daw, project }
}

fn pretty_executable_name(name: &str) -> String {
    name.replace(['_', '-'], " ")
        .split_whitespace()
        .map(|part| {
            if part.chars().all(|character| character.is_ascii_digit()) {
                part.to_owned()
            } else if part.len() <= 1 {
                part.to_uppercase()
            } else {
                let mut characters = part.chars();
                characters
                    .next()
                    .map(|first| {
                        let mut output = first.to_uppercase().to_string();
                        output.extend(characters);
                        output
                    })
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn extract_project_name(title: &str) -> Option<String> {
    let lower = title.to_ascii_lowercase();
    for extension in [
        ".cpr",
        ".als",
        ".ptx",
        ".rpp",
        ".flp",
        ".aup",
        ".logicx",
        ".logic",
        ".npr",
        ".studio",
        ".song",
        ".band",
        ".prproj",
        ".cakewalk",
    ] {
        if let Some(end) = lower.find(extension) {
            let prefix = &title[..end];
            let separator = [
                prefix.rfind('\\'),
                prefix.rfind('/'),
                prefix.rfind(" - ").map(|index| index + 2),
                prefix.rfind('–'),
                prefix.rfind('—'),
                prefix.rfind('['),
                prefix.rfind('('),
                prefix.rfind(']'),
            ]
            .into_iter()
            .flatten()
            .max();
            let start = separator.map(|index| index + 1).unwrap_or(0);
            let name = prefix[start..]
                .trim_matches(|character: char| {
                    character.is_whitespace()
                        || matches!(character, '-' | '–' | '—' | '[' | ']' | '(' | ')')
                })
                .trim();
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
    }

    let parts: Vec<_> = title
        .split(['–', '—'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() > 1 {
        return Some(parts.join(" - "));
    }
    None
}

#[cfg(windows)]
fn main_window_title() -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible,
    };
    use windows::core::BOOL;

    static TITLE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    let title = TITLE.get_or_init(|| Mutex::new(None));
    *title.lock().ok()? = None;
    let current_process = unsafe { GetCurrentProcessId() };

    unsafe extern "system" fn enumerate(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        static TITLE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
        let title = TITLE.get_or_init(|| Mutex::new(None));
        let current_process = unsafe { GetCurrentProcessId() };
        let mut window_process = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut window_process)) };
        if window_process != current_process || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }

        let length = unsafe { GetWindowTextLengthW(hwnd) };
        if length <= 0 {
            return BOOL(1);
        }
        let mut buffer = vec![0u16; length as usize + 1];
        let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        if copied <= 0 {
            return BOOL(1);
        }
        let candidate = String::from_utf16_lossy(&buffer[..copied as usize]);
        if candidate.eq_ignore_ascii_case("Studio Audio Caster") {
            return BOOL(1);
        }
        if let Ok(mut current) = title.lock()
            && current
                .as_ref()
                .map(|title| candidate.len() > title.len())
                .unwrap_or(true)
        {
            *current = Some(candidate);
        }
        BOOL(1)
    }

    let _ = unsafe { EnumWindows(Some(enumerate), LPARAM(current_process as isize)) };
    title.lock().ok()?.clone()
}

#[cfg(not(windows))]
fn main_window_title() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_common_project_names_from_window_titles() {
        assert_eq!(
            extract_project_name("Cubase Pro 14 - New Mix.cpr"),
            Some("New Mix".into())
        );
        assert_eq!(
            extract_project_name("D:\\Sessions\\Recording.als - Ableton Live"),
            Some("Recording".into())
        );
        assert_eq!(extract_project_name("Pro Tools"), None);
    }
}
