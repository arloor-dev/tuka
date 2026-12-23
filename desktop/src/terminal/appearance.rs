//! The appearance-only subset of Ghostty's config. Never interpret commands,
//! keybindings or includes from downloaded themes.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const TEMPLATE: &str = r#"# Tuka 内置终端 · 保存后在「设置 → 通用与存储 → 外观」点击「重新加载」。
# 去掉行首的 # 启用示例。未设置的字体和字号跟随 Tuka。
# font-family = "JetBrains Mono"
# font-size = 14

# 可直接粘贴 Ghostty 主题内容，或引用本机已有的主题名或绝对路径。
# 同目录下的 themes 文件夹可存放下载的主题。
# theme = Catppuccin Mocha
# theme = light:Catppuccin Latte,dark:Catppuccin Mocha

# 这里的颜色会覆盖主题。palette 索引为 0–255。
# foreground = #abb2bf
# background = #282c34
# cursor-color = #528bff
# cursor-text = #282c34
# selection-background = #3e4451
# selection-foreground = #ffffff
# palette = 1=#e06c75
# palette = 2=#98c379
"#;

pub fn path() -> PathBuf {
    crate::instance::resolve_data_dir().join("terminal.ghostty")
}

pub fn edit() -> Result<()> {
    let path = path();
    fs::create_dir_all(path.parent().unwrap())?;
    match fs::File::create_new(&path) {
        Ok(mut file) => file.write_all(TEMPLATE.as_bytes())?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    #[cfg(target_os = "macos")]
    let mut editor = {
        let mut cmd = std::process::Command::new("/usr/bin/open");
        cmd.arg("-t");
        cmd
    };
    #[cfg(windows)]
    let mut editor = std::process::Command::new("notepad.exe");
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut editor = std::process::Command::new("xdg-open");
    let mut child = editor
        .arg(&path)
        .spawn()
        .with_context(|| format!("无法打开 {}", path.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[derive(Debug, Default)]
pub struct Appearance {
    pub dark: bool,
    pub families: Vec<String>,
    pub size: Option<f32>,
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub cursor: Option<u32>,
    pub cursor_text: Option<u32>,
    pub selection_fg: Option<u32>,
    pub selection_bg: Option<u32>,
    pub palette: std::collections::BTreeMap<u8, u32>,
}

impl Appearance {
    pub fn defaults(dark: bool) -> Self {
        Self {
            dark,
            ..Self::default()
        }
    }

    fn apply(&mut self, text: &str) -> Result<()> {
        for (line, key, value) in entries(text) {
            self.set(key, value)
                .with_context(|| format!("第 {line} 行 {key}"))?;
        }
        Ok(())
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let color = || {
            if value.is_empty() {
                Ok(None)
            } else {
                rgb(value).map(Some)
            }
        };
        match key {
            "font-family" if value.is_empty() => self.families.clear(),
            "font-family" => self.families.push(value.to_owned()),
            "font-size" if value.is_empty() => self.size = None,
            "font-size" => {
                let size: f32 = value.parse().context("字号应为数字")?;
                ensure!((6.0..=96.0).contains(&size), "字号范围为 6–96");
                self.size = Some(size);
            }
            "background" => self.background = color()?,
            "foreground" => self.foreground = color()?,
            "cursor-color" => self.cursor = color()?,
            "cursor-text" => self.cursor_text = color()?,
            "selection-foreground" => self.selection_fg = color()?,
            "selection-background" => self.selection_bg = color()?,
            "palette" if value.is_empty() => self.palette.clear(),
            "palette" => {
                let (index, value) = value.split_once('=').context("格式为 0=#RRGGBB")?;
                let index = index.trim();
                let (digits, base) = [("0x", 16), ("0o", 8), ("0b", 2)]
                    .into_iter()
                    .find_map(|(p, b)| index.strip_prefix(p).map(|n| (n, b)))
                    .unwrap_or((index, 10));
                let index = u8::from_str_radix(digits, base).context("颜色索引范围为 0–255")?;
                self.palette.insert(index, rgb(value.trim())?);
            }
            _ => {}
        }
        Ok(())
    }
}

fn rgb(value: &str) -> Result<u32> {
    let digits = value.strip_prefix('#').unwrap_or(value);
    ensure!(
        digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "颜色格式为 #RRGGBB 或 RRGGBB"
    );
    Ok(u32::from_str_radix(digits, 16)?)
}

fn entries(text: &str) -> impl Iterator<Item = (usize, &str, &str)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .filter_map(|(line, raw)| {
            let raw = raw.trim();
            if raw.starts_with('#') {
                return None;
            }
            let (key, value) = raw.split_once('=')?;
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(value);
            Some((line + 1, key.trim(), value))
        })
}

fn theme_names(value: &str) -> Result<[&str; 2]> {
    if !value.starts_with("light:") && !value.starts_with("dark:") {
        return Ok([value; 2]);
    }
    let mut names = [""; 2];
    for part in value.split(',') {
        let (mode, name) = part
            .split_once(':')
            .context("主题格式为 light:名称,dark:名称")?;
        let index = match mode.trim() {
            "light" => 0,
            "dark" => 1,
            _ => bail!("主题模式应为 light 或 dark"),
        };
        names[index] = name.trim();
    }
    ensure!(!names.contains(&""), "请同时指定 light 和 dark 主题");
    Ok(names)
}

fn theme_path(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    ensure!(
        path.file_name() == Some(path.as_os_str()),
        "主题请使用文件名或绝对路径"
    );
    let mut roots = vec![dir.join("themes")];
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|p| p.join(".config")))
    {
        roots.push(xdg.join("ghostty/themes"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Library/Application Support/com.mitchellh.ghostty/themes"));
        roots.push(home.join("Applications/Ghostty.app/Contents/Resources/ghostty/themes"));
        roots.push("/Applications/Ghostty.app/Contents/Resources/ghostty/themes".into());
    }
    if let Some(resources) = std::env::var_os("GHOSTTY_RESOURCES_DIR") {
        roots.push(PathBuf::from(resources).join("themes"));
    }
    for root in roots {
        for file in [root.join(name), root.join(format!("{name}.ghostty"))] {
            if file.is_file() {
                return Ok(file);
            }
        }
    }
    bail!(
        "找不到主题「{name}」，请放入 {} 或使用绝对路径",
        dir.join("themes").display()
    )
}

pub fn load(path: &Path) -> Result<[Arc<Appearance>; 2]> {
    let config = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let theme = entries(&config)
        .filter(|(_, key, _)| *key == "theme")
        .last();
    let names = match theme {
        Some((line, _, value)) => {
            theme_names(value).with_context(|| format!("第 {line} 行 theme"))?
        }
        None => [""; 2],
    };
    let mut modes = [Appearance::defaults(false), Appearance::defaults(true)];
    for (appearance, name) in modes.iter_mut().zip(names) {
        if !name.is_empty() {
            let file = theme_path(path.parent().unwrap(), name)?;
            let text = fs::read_to_string(&file).with_context(|| file.display().to_string())?;
            appearance
                .apply(&text)
                .with_context(|| file.display().to_string())?;
        }
        appearance.apply(&config).context("terminal.ghostty")?;
    }
    Ok(modes.map(Arc::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghostty_syntax_and_resets() {
        let mut style = Appearance::defaults(true);
        style.apply(TEMPLATE).unwrap();
        assert!(style.families.is_empty() && style.palette.is_empty() && style.size.is_none());
        style.apply("\u{feff}  # Comment\r\nfont-family = \"SF Mono\"\r\nfont-family=Menlo\nfont-size=13.5\npalette = 0x01 = #000011\npalette = 1=AbCdEf\npalette=255=#010203\ncommand = ignored\nforeground=ffffff").unwrap();
        assert_eq!(style.families, ["SF Mono", "Menlo"]);
        assert_eq!(style.size, Some(13.5));
        assert_eq!(style.foreground, Some(0xffffff));
        assert_eq!(style.palette[&1], 0xabcdef);
        assert_eq!(style.palette[&255], 0x010203);
        style
            .apply("font-family=\nfont-size=\nforeground=\npalette=")
            .unwrap();
        assert!(style.families.is_empty() && style.palette.is_empty());
        assert_eq!((style.size, style.foreground), (None, None));
        for bad in [
            "palette=256=000000",
            "palette=0=xx",
            "background=#f00ffz",
            "font-size=NaN",
            "font-size=0",
            "font-size=1000000",
        ] {
            let err = style.apply(&format!("# ok\n{bad}")).unwrap_err();
            assert!(err.to_string().contains("第 2 行"));
        }
    }

    #[test]
    fn theme_files_and_local_overrides() {
        let dir = std::env::temp_dir().join(format!("tuka-themes-{}", rand::random::<u64>()));
        let themes = dir.join("themes");
        fs::create_dir_all(&themes).unwrap();
        let path = dir.join("terminal.ghostty");
        assert!(load(&path).unwrap()[1].dark);
        fs::write(
            themes.join("Day Theme"),
            "background=ffffff\npalette=1=aa0000",
        )
        .unwrap();
        let night = themes.join("Night.ghostty");
        fs::write(&night, "theme=ignored\nbackground=#101010\nforeground=eeeeee\npalette=1=ff0000\ncursor-color=123456\ncursor-text=#654321\nselection-background=010203\nselection-foreground=fedcba").unwrap();
        fs::write(
            &path,
            "palette=1=#ffeedd\ntheme = dark:Night, light:Day Theme\nfont-size=15",
        )
        .unwrap();
        let [light, dark] = load(&path).unwrap();
        assert_eq!(light.background, Some(0xffffff));
        assert_eq!(dark.background, Some(0x101010));
        assert_eq!(dark.cursor, Some(0x123456));
        assert_eq!(dark.cursor_text, Some(0x654321));
        assert_eq!(dark.selection_bg, Some(0x010203));
        assert_eq!(dark.selection_fg, Some(0xfedcba));
        for style in [light, dark] {
            assert_eq!(style.size, Some(15.));
            assert_eq!(style.palette[&1], 0xffeedd);
        }
        fs::write(&path, format!("theme = \"{}\"", night.display())).unwrap();
        assert_eq!(load(&path).unwrap()[0].palette[&1], 0xff0000);
        fs::write(&path, "theme = light:Day Theme").unwrap();
        assert!(load(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
