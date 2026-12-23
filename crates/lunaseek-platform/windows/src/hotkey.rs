//! 把配置里的热键文字解析成 `RegisterHotKey` 的参数。

use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_F1, VK_SPACE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub(crate) modifiers: HOT_KEY_MODIFIERS,
    pub(crate) key: u32,
}

impl Hotkey {
    /// 形如 `Alt+Space`、`Ctrl+Shift+K`、`F9`。主键可以是字母、数字、`F1`–`F24` 或 `Space`。
    /// 除功能键外至少要有一个修饰键，否则会吞掉正常打字。
    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = MOD_NOREPEAT.0;
        let mut key = None;
        for part in text.split('+') {
            let part = part.trim().to_ascii_lowercase();
            let modifier = match part.as_str() {
                "alt" => MOD_ALT.0,
                "ctrl" | "control" => MOD_CONTROL.0,
                "shift" => MOD_SHIFT.0,
                "win" => MOD_WIN.0,
                _ => {
                    if key.replace(main_key(&part)?).is_some() {
                        return None;
                    }
                    continue;
                }
            };
            modifiers |= modifier;
        }
        let key = key?;
        let function_key = (u32::from(VK_F1.0)..u32::from(VK_F1.0) + 24).contains(&key);
        if modifiers == MOD_NOREPEAT.0 && !function_key {
            return None;
        }
        Some(Self {
            modifiers: HOT_KEY_MODIFIERS(modifiers),
            key,
        })
    }
}

fn main_key(name: &str) -> Option<u32> {
    if name == "space" {
        return Some(u32::from(VK_SPACE.0));
    }
    if let [letter] = name.as_bytes() {
        // 字母和数字的虚拟键码就是大写 ASCII。
        return letter
            .is_ascii_alphanumeric()
            .then(|| u32::from(letter.to_ascii_uppercase()));
    }
    let number: u32 = name.strip_prefix('f')?.parse().ok()?;
    (1..=24)
        .contains(&number)
        .then(|| u32::from(VK_F1.0) + number - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> (u32, u32) {
        let hotkey = Hotkey::parse(text).unwrap_or_else(|| panic!("{text} 应该有效"));
        (hotkey.modifiers.0 & !MOD_NOREPEAT.0, hotkey.key)
    }

    #[test]
    fn reads_modifiers_and_the_main_key() {
        assert_eq!(parsed("Alt+Space"), (MOD_ALT.0, 0x20));
        assert_eq!(
            parsed(" ctrl + SHIFT + k "),
            (MOD_CONTROL.0 | MOD_SHIFT.0, 0x4B)
        );
        assert_eq!(parsed("Win+1"), (MOD_WIN.0, 0x31));
        assert_eq!(parsed("F9"), (0, 0x78));
    }

    #[test]
    fn rejects_incomplete_or_unknown_combinations() {
        for text in [
            "",
            "Alt",
            "K",
            "Space",
            "Alt+",
            "Alt+A+B",
            "Alt+F25",
            "Alt+回车",
        ] {
            assert_eq!(Hotkey::parse(text), None, "{text}");
        }
    }
}
