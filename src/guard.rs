//! What may be opened on the hidden desktop, and how. Keeps new windows off the user's
//! screen (no handoff to running apps, no terminal delegation) and keeps live browser
//! profiles untouched. Only the direct launch target is checked, not what it starts later.

use anyhow::{anyhow, Result};
use base64::Engine;
use std::path::{Path, PathBuf};

/// Internal subcommand that runs an encoded command line inside a console.
pub const CONSOLE_COMMAND: &str = "__console";

#[derive(Debug)]
pub struct Prepared {
    pub command_line: String,
    /// Working directory a shortcut asks for.
    pub cwd: Option<String>,
    pub agent_profile: bool,
}

const CHROMIUM: [&str; 7] = [
    "chrome",
    "chrome_proxy",
    "msedge",
    "msedge_proxy",
    "brave",
    "chromium",
    "vivaldi",
];

/// Apps that hand a new launch to the instance already running on the user's screen.
const SINGLE_INSTANCE: [&str; 22] = [
    "code",
    "code - insiders",
    "cursor",
    "discord",
    "telegram",
    "slack",
    "teams",
    "ms-teams",
    "olk",
    "outlook",
    "winword",
    "excel",
    "powerpnt",
    "onenote",
    "spotify",
    "steam",
    "zoom",
    "whatsapp",
    "obsidian",
    "notion",
    "signal",
    "opera",
];

/// Browser profiles of the agent, separate from the user's own. They persist: a login made
/// there stays until the folder is removed.
pub fn agent_profile_root() -> PathBuf {
    crate::config::app_data_dir().join("browser-profiles")
}
pub fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            out.extend(std::iter::repeat_n('\\', backslashes));
            backslashes = 0;
            out.push(ch);
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

fn join(program: &str, args: &[String]) -> String {
    let mut cmd = quote(program);
    for a in args {
        cmd.push(' ');
        cmd.push_str(&quote(a));
    }
    cmd
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

fn installed_browser(stem: &str) -> Option<PathBuf> {
    let rel = match stem {
        "chrome" => "Google\\Chrome\\Application\\chrome.exe",
        "msedge" => "Microsoft\\Edge\\Application\\msedge.exe",
        "brave" => "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        "firefox" => "Mozilla Firefox\\firefox.exe",
        _ => return None,
    };
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| env_dir(v))
        .map(|d| d.join(rel))
        .find(|p| p.is_file())
}

fn with_extensions(base: PathBuf) -> Option<PathBuf> {
    if base.extension().is_some() && base.is_file() {
        return Some(base);
    }
    for ext in ["exe", "com", "cmd", "bat"] {
        let mut s = base.clone().into_os_string();
        s.push(".");
        s.push(ext);
        let p = PathBuf::from(s);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn resolve_program(exe: &str, cwd: Option<&str>) -> Option<PathBuf> {
    if exe.contains(['\\', '/']) {
        let p = Path::new(exe);
        let p = match cwd {
            Some(c) if p.is_relative() => Path::new(c).join(p),
            _ => p.to_path_buf(),
        };
        return with_extensions(p);
    }
    let lower = exe.to_ascii_lowercase();
    if let Some(p) = installed_browser(lower.trim_end_matches(".exe")) {
        return Some(p);
    }
    let system = env_dir("SystemRoot").map(|r| [r.join("System32"), r.clone()]);
    system
        .into_iter()
        .flatten()
        .chain(
            std::env::var_os("PATH")
                .map(|v| std::env::split_paths(&v).collect::<Vec<_>>())
                .unwrap_or_default(),
        )
        .find_map(|d| with_extensions(d.join(exe)))
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// PE subsystem 3: the program allocates a console when started without one.
fn is_console_program(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> std::io::Result<u16> {
        let mut f = std::fs::File::open(path)?;
        let mut off = [0u8; 4];
        f.seek(SeekFrom::Start(0x3C))?;
        f.read_exact(&mut off)?;
        let mut sub = [0u8; 2];
        f.seek(SeekFrom::Start(
            u32::from_le_bytes(off) as u64 + 4 + 20 + 68,
        ))?;
        f.read_exact(&mut sub)?;
        Ok(u16::from_le_bytes(sub))
    };
    matches!(read(), Ok(3))
}

/// Store apps (and their aliases) refuse the desktop's job and may open elsewhere.
fn is_packaged(program: &str) -> bool {
    program
        .to_ascii_lowercase()
        .replace('/', "\\")
        .contains("\\windowsapps\\")
}

/// Windows names these for documents it opens itself, possibly on the user's screen.
fn is_broker(program: &str) -> bool {
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program);
    let stem = name.to_ascii_lowercase();
    let stem = stem.strip_suffix(".exe").unwrap_or(&stem);
    matches!(
        stem,
        "launchwinapp" | "openwith" | "rundll32" | "dllhost" | "explorer"
    )
}

/// The app a Squirrel updater (`Update.exe --processStart App.exe`) is asked to start.
fn squirrel_target(args: &[String]) -> Option<String> {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        let a = a.trim();
        let name = a.trim_start_matches(['-', '/']);
        if name.len() == a.len() {
            continue;
        }
        let (name, value) = match name.split_once(['=', ':']) {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (name, None),
        };
        if name.eq_ignore_ascii_case("processStart")
            || name.eq_ignore_ascii_case("processStartAndWait")
        {
            let target = value.or_else(|| args.next().cloned())?;
            let target = target.trim().trim_matches('"').to_ascii_lowercase();
            let file = target.rsplit(['\\', '/']).next().unwrap_or(&target);
            return Some(file.strip_suffix(".exe").unwrap_or(file).to_string());
        }
    }
    None
}

/// Windows opens many documents with Store apps; these desktop programs can show them instead.
fn stand_in(file: &Path) -> Result<String> {
    let found = if has_extension(
        file,
        &[
            "txt", "log", "md", "csv", "json", "xml", "ini", "toml", "yml", "yaml",
        ],
    ) {
        env_dir("SystemRoot").map(|root| root.join("System32\\notepad.exe"))
    } else if has_extension(
        file,
        &[
            "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "pdf", "htm", "html", "mp3", "mp4",
            "webm",
        ],
    ) {
        installed_browser("chrome").or_else(|| installed_browser("msedge"))
    } else {
        None
    };
    found
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| {
            anyhow!(
                "no program on the hidden desktop opens '{}'",
                file.to_string_lossy()
            )
        })
}

const CHROMIUM_SWITCHES: [&str; 18] = [
    "user-data-dir",
    "new-window",
    "incognito",
    "inprivate",
    "app",
    "window-size",
    "window-position",
    "start-maximized",
    "start-fullscreen",
    "kiosk",
    "lang",
    "mute-audio",
    "force-device-scale-factor",
    "disable-gpu",
    "disable-notifications",
    "hide-crash-restore-bubble",
    "no-first-run",
    "no-default-browser-check",
];

const FIREFOX_SWITCHES: [&str; 9] = [
    "profile",
    "no-remote",
    "url",
    "new-window",
    "new-tab",
    "private-window",
    "width",
    "height",
    "kiosk",
];

/// `--name=value`, `-name=value` or `/name=value`, as browsers accept them on Windows.
fn switch(arg: &str) -> Option<(String, Option<&str>)> {
    let body = arg
        .strip_prefix("--")
        .or_else(|| arg.strip_prefix('-'))
        .or_else(|| arg.strip_prefix('/'))?;
    Some(match body.split_once('=') {
        Some((k, v)) => (k.to_ascii_lowercase(), Some(v.trim_matches('"'))),
        None => (body.to_ascii_lowercase(), None),
    })
}

fn normalized(p: &Path) -> String {
    let full = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = full.to_string_lossy().replace('/', "\\").to_lowercase();
    s.strip_prefix("\\\\?\\")
        .unwrap_or(&s)
        .trim_end_matches('\\')
        .to_string()
}

fn within(path: &str, root: &Path) -> bool {
    let root = normalized(root);
    path == root || path.starts_with(&format!("{root}\\"))
}

/// A profile directory given by the caller must not be one of the user's own. Returns the
/// absolute path, which is what the browser then gets.
fn check_profile_dir(value: &str, cwd: Option<&str>) -> Result<PathBuf> {
    if value.is_empty() {
        return Err(anyhow!("empty profile directory"));
    }
    let p = Path::new(value);
    let p = match cwd {
        Some(c) if p.is_relative() => Path::new(c).join(p),
        _ => p.to_path_buf(),
    };
    if p.is_relative() || p.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(anyhow!(
            "profile directory must be an absolute path without '..'"
        ));
    }
    let p: PathBuf = p.components().collect();
    let path = normalized(&p);
    // A share or a network drive can reach the same folders under a name the checks miss.
    if path.as_bytes().get(1) != Some(&b':') {
        return Err(anyhow!(
            "refused: profile directory must be on a local drive"
        ));
    }
    let local = env_dir("LOCALAPPDATA").unwrap_or_default();
    let live = [
        env_dir("APPDATA").unwrap_or_default(),
        local.join("Google"),
        local.join("Microsoft"),
        local.join("BraveSoftware"),
        local.join("Chromium"),
        local.join("Vivaldi"),
        local.join("Mozilla"),
        local.join("Yandex"),
        local.join("librewolf"),
    ];
    if live.iter().any(|root| within(&path, root)) {
        return Err(anyhow!(
            "refused: '{value}' is where the user's own profiles live; it is never used on the hidden desktop"
        ));
    }
    Ok(p)
}

/// `console_window`: console programs get their own window on the hidden desktop, as opposed
/// to running windowless with the caller's input and output.
pub fn prepare(
    exe: &str,
    args: &[String],
    cwd: Option<&str>,
    profile_root: &Path,
    console_window: bool,
    by_user: bool,
) -> Result<Prepared> {
    let mut exe = exe.trim().to_string();
    let mut args = args.to_vec();
    let mut link_cwd = None;
    if exe.is_empty() {
        return Err(anyhow!("nothing to launch"));
    }

    let lower = exe.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let browser = installed_browser("chrome")
            .or_else(|| installed_browser("msedge"))
            .ok_or_else(|| anyhow!("no Chrome or Edge found to open the link"))?;
        args.insert(0, exe);
        exe = browser.to_string_lossy().into_owned();
    } else if lower.contains("://") || lower.starts_with("shell:") || lower.starts_with("ms-") {
        return Err(anyhow!(
            "refused: '{exe}' is opened by the Windows shell, which would show it on the user's screen"
        ));
    }

    let mut resolved = resolve_program(&exe, cwd);
    // Shortcuts and documents become the program they stand for, which is then checked.
    if let Some(file) = resolved.clone() {
        if has_extension(&file, &["lnk"]) {
            let link = crate::shell::read_link(&file)?;
            let mut all = link.args;
            all.retain(|a| !a.starts_with("--profile-directory"));
            all.append(&mut args);
            args = all;
            exe = link.target;
            link_cwd = link.workdir;
            resolved = resolve_program(&exe, cwd);
        }
    }
    if let Some(file) = resolved.clone() {
        if !has_extension(&file, &["exe", "com", "cmd", "bat"]) {
            let program = match crate::shell::associated_program(&file) {
                Some(program) if !is_packaged(&program) && !is_broker(&program) => program,
                _ => stand_in(&file)?,
            };
            args.insert(0, file.to_string_lossy().into_owned());
            exe = program;
            resolved = Some(PathBuf::from(&exe));
        }
    }
    let stem = resolved
        .as_deref()
        .unwrap_or_else(|| Path::new(&exe))
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".cmd"))
        .or_else(|| stem.strip_suffix(".bat"))
        .unwrap_or(&stem)
        .to_string();
    let started = squirrel_target(&args);
    let stem = started.clone().unwrap_or(stem);
    let program = resolved
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.clone());

    let joined = args.join(" ").to_ascii_lowercase();
    if stem == "operguard" || (joined.contains("operguard") && joined.contains("request")) {
        return Err(anyhow!(
            "refused: operguard asks the user for permission and its window must stay on his real screen; run it without panefly"
        ));
    }
    // The shared viewer would be capturing itself and hang the desktop.
    let opens_viewer = stem == "paneflyw" || stem == "panefly" && joined.contains("view");
    if opens_viewer && !joined.contains("--standalone") {
        return Err(anyhow!(
            "refused: the viewer belongs on the user's screen; run it there, only when he asks"
        ));
    }
    if matches!(stem.as_str(), "explorer" | "openwith" | "launchwinapp") {
        return Err(anyhow!(
            "refused: explorer.exe passes windows to the shell on the user's screen"
        ));
    }
    if stem == "wt" || stem == "windowsterminal" {
        return Err(anyhow!(
            "refused: Windows Terminal joins the window on the user's screen; launch cmd or pwsh instead"
        ));
    }
    if is_packaged(&program) {
        return Err(anyhow!(
            "refused: '{exe}' is a Store app, which cannot be kept on the hidden desktop"
        ));
    }

    if matches!(stem.as_str(), "cmd" | "pwsh" | "powershell") && opens_browser(&args) {
        return Err(anyhow!(
            "refused: this asks the shell to open a browser, which would use the user's own profile; launch the browser or the URL directly"
        ));
    }

    let yandex = stem == "browser" && program.to_ascii_lowercase().contains("yandex");
    let mut agent_profile = false;
    let chromium = yandex || CHROMIUM.contains(&stem.as_str());
    let firefox = stem == "firefox" || stem == "librewolf";
    let own_dirs = if chromium {
        own_profile_dirs(&mut args, cwd)?
    } else if firefox {
        firefox_profile_dirs(&mut args, cwd)?
    } else {
        Vec::new()
    };
    let shares_logins = own_dirs.is_empty()
        || own_dirs
            .iter()
            .any(|d| within(&normalized(d), profile_root) || within(&normalized(profile_root), d));
    if (chromium || firefox) && shares_logins {
        let allowed: &[&str] = if chromium {
            &CHROMIUM_SWITCHES
        } else {
            &FIREFOX_SWITCHES
        };
        let refused = args
            .iter()
            .map(|a| a.trim())
            // Chromium takes everything after a bare `--` as pages to open.
            .take_while(|a| !(chromium && *a == "--"))
            .find(|a| switch(a).is_some_and(|(name, _)| !allowed.contains(&name.as_str())));
        if let Some(a) = refused {
            return Err(anyhow!(
                "refused: '{a}' is not passed to a browser on the agent profile, which keeps the user's logins; pass only pages, or use your own --user-data-dir (Firefox: -profile)"
            ));
        }
    }
    if (chromium || firefox) && own_dirs.is_empty() {
        let dir = profile_root.join(stem.trim_end_matches("_proxy"));
        std::fs::create_dir_all(&dir)?;
        if chromium {
            args.insert(0, format!("--user-data-dir={}", dir.display()));
            args.insert(1, "--no-first-run".to_string());
            args.insert(2, "--no-default-browser-check".to_string());
            // The browser is ended together with the desktop, which it would report as a crash.
            args.insert(3, "--hide-crash-restore-bubble".to_string());
        } else {
            args.insert(0, "-no-remote".to_string());
            args.insert(1, "-profile".to_string());
            args.insert(2, dir.to_string_lossy().into_owned());
        }
        agent_profile = true;
    } else if chromium || firefox {
    } else if started.is_some() || SINGLE_INSTANCE.contains(&stem.as_str()) {
        // Only these are known to start a separate copy for a separate data directory.
        let separable = matches!(stem.as_str(), "code" | "code - insiders" | "cursor");
        // The user may start their own app here while it is not running on their screen.
        let idle = by_user && !crate::shell::process_running(&stem);
        if !(idle || separable && !own_profile_dirs(&mut args, cwd)?.is_empty()) {
            return Err(anyhow!(
                "refused: '{stem}' hands new windows to the copy running on the user's screen"
            ));
        }
    }

    let batch = resolved.as_deref().is_some_and(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    });
    let mut command_line = if batch {
        let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
        format!(
            "{} /d /s /c \"{}\"",
            quote(&shell),
            batch_line(&program, &args)?
        )
    } else {
        join(&program, &args)
    };
    if console_window && (batch || resolved.as_deref().is_some_and(is_console_program)) {
        // Classic conhost, so Windows Terminal on the user's screen never takes the console over.
        // conhost re-quotes what it is given, so the command line goes through panefly encoded.
        let host = std::env::current_exe()?;
        command_line = format!(
            "{} {} {CONSOLE_COMMAND} {}",
            quote(&conhost()),
            quote(&host.to_string_lossy()),
            base64::engine::general_purpose::STANDARD.encode(&command_line)
        );
    }
    Ok(Prepared {
        cwd: link_cwd,
        command_line,
        agent_profile,
    })
}

/// The `--user-data-dir` switches given by the caller, checked to be safe to use and rewritten
/// to absolute paths, so the browser cannot read them differently.
fn own_profile_dirs(args: &mut [String], cwd: Option<&str>) -> Result<Vec<PathBuf>> {
    let mut own = Vec::new();
    // Browsers ignore switches after a bare `--`.
    for a in args.iter_mut().take_while(|a| a.trim() != "--") {
        let value = match switch(a.trim()) {
            Some((name, value)) if name == "user-data-dir" => value.unwrap_or("").to_string(),
            _ => continue,
        };
        let dir = check_profile_dir(&value, cwd)?;
        *a = format!("--user-data-dir={}", dir.display());
        own.push(dir);
    }
    Ok(own)
}

/// The same for Firefox's `-profile`, which may be given once.
fn firefox_profile_dirs(args: &mut Vec<String>, cwd: Option<&str>) -> Result<Vec<PathBuf>> {
    let mut own = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let found = switch(args[i].trim()).map(|(name, value)| (name, value.map(str::to_string)));
        i += 1;
        let Some((name, value)) = found else {
            continue;
        };
        if name == "p" || name == "profilemanager" {
            return Err(anyhow!(
                "refused: named Firefox profiles belong to the user"
            ));
        }
        if name != "profile" {
            continue;
        }
        if !own.is_empty() {
            return Err(anyhow!("refused: -profile may be given once"));
        }
        let inline = value.is_some();
        // Rewritten in full: Firefox does not read a switch with spaces around it.
        args[i - 1] = "-profile".to_string();
        let value = value.or_else(|| args.get(i).cloned()).unwrap_or_default();
        let dir = check_profile_dir(&value, cwd)?;
        let path = dir.to_string_lossy().into_owned();
        if inline {
            args.insert(i, path);
        } else {
            args[i] = path;
        }
        i += 1;
        own.push(dir);
    }
    Ok(own)
}

/// An absolute path to a program, which is one word even with spaces in it.
fn is_program_path(word: &str) -> bool {
    (matches!(word.get(1..3), Some(":\\" | ":/"))
        || word.starts_with("\\\\")
        || word.starts_with('%'))
        && word.ends_with(".exe")
        && !word.contains(['&', '|', ';', '"'])
}

/// A switch after which a shell takes a command: `/c`, `/k`, `/r`, `-c`, `-Command` and its
/// abbreviations.
fn is_command_switch(word: &str) -> bool {
    matches!(word, "/c" | "/k" | "/r") || (word.len() > 1 && "-command".starts_with(word))
}

fn is_flag(word: &str) -> bool {
    word.starts_with('-') || word.starts_with('/')
}

fn is_command_position(command: &[String]) -> bool {
    command.last().is_some_and(|w| is_command_switch(w)) || command.iter().all(|w| is_flag(w))
}

/// Splits shell text into commands and their words, adding to the last command. Quotes keep a
/// word together; a quoted command line in command position is split as well.
fn split_commands(text: &str, commands: &mut Vec<Vec<String>>) {
    fn push(word: &mut String, commands: &mut Vec<Vec<String>>) {
        if word.is_empty() {
            return;
        }
        let word = std::mem::take(word);
        let Some(command) = commands.last_mut() else {
            return;
        };
        let nested = is_command_position(command)
            && !is_program_path(&word)
            && word.contains([' ', '\t', ';', '&', '|']);
        command.push(word.clone());
        if nested {
            let mut inner = vec![Vec::new()];
            split_commands(&word, &mut inner);
            commands.splice(0..0, inner);
        }
    }
    let mut word = String::new();
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if ";&|(){}\n".contains(c) => {
                push(&mut word, commands);
                commands.push(Vec::new());
            }
            None if c.is_whitespace() || c == ',' => push(&mut word, commands),
            None => word.push(c),
        }
    }
    push(&mut word, commands);
}

/// `start chrome`, `Start-Process https://...`, `chrome.exe` as a command. Only what can be
/// read from the command line: scripts and encoded commands are not inspected.
fn opens_browser(args: &[String]) -> bool {
    const BROWSERS: [&str; 6] = ["chrome", "msedge", "brave", "firefox", "vivaldi", "opera"];
    const OPENERS: [&str; 6] = [
        "start",
        "start-process",
        "saps",
        "ii",
        "invoke-item",
        "explorer",
    ];
    let mut commands = vec![Vec::new()];
    for arg in args {
        let arg = arg.to_ascii_lowercase();
        match commands.last_mut() {
            Some(command) if is_program_path(&arg) => command.push(arg),
            _ => split_commands(&arg, &mut commands),
        }
    }
    let browser = |word: &str| {
        let name = word.rsplit(['\\', '/']).next().unwrap_or(word);
        BROWSERS.contains(&name.strip_suffix(".exe").unwrap_or(name))
    };
    let web = |word: &str| {
        ["http://", "https://", "microsoft-edge:"]
            .iter()
            .any(|p| word.starts_with(p))
    };
    let opens = |words: &[String]| {
        let mut words = words.iter().map(String::as_str).skip_while(|w| is_flag(w));
        let Some(first) = words.next() else {
            return false;
        };
        browser(first) || (OPENERS.contains(&first) && words.any(|w| browser(w) || web(w)))
    };
    // A command starts the line, and again after each switch that hands one to a shell.
    commands.iter().any(|command| {
        opens(command)
            || (0..command.len())
                .any(|i| is_command_switch(&command[i]) && opens(&command[i + 1..]))
    })
}
/// The part of `cmd /s /c "..."` that runs a batch file with its arguments.
fn batch_line(program: &str, args: &[String]) -> Result<String> {
    let mut line = format!("\"{program}\"");
    for a in args {
        if a.contains(['"', '%', '\r', '\n']) {
            return Err(anyhow!(
                "refused: cmd cannot pass '{a}' to a batch file unchanged"
            ));
        }
        line.push(' ');
        if a.is_empty() || a.contains([' ', '\t', '&', '|', '<', '>', '^', '(', ')']) {
            line.push_str(&format!("\"{a}\""));
        } else {
            line.push_str(a);
        }
    }
    Ok(line)
}

fn conhost() -> String {
    env_dir("SystemRoot")
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
        .join("System32\\conhost.exe")
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        std::env::temp_dir().join("panefly-guard-test")
    }

    fn run(exe: &str, args: &[&str]) -> Result<Prepared> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        prepare(exe, &args, None, &root(), true, false)
    }

    #[test]
    fn chromium_gets_the_agent_profile() {
        let p = run("C:\\nowhere\\chrome.exe", &["https://example.com"]).unwrap();
        assert!(p.agent_profile);
        assert!(p.command_line.contains("--user-data-dir="));
        assert!(p.command_line.contains("panefly-guard-test"));
    }

    #[test]
    fn live_profiles_are_refused() {
        let local = std::env::var("LOCALAPPDATA").unwrap();
        let live = format!("--user-data-dir={local}\\Google\\Chrome\\User Data");
        assert!(run("C:\\nowhere\\chrome.exe", &[&live]).is_err());
        let slash = format!(
            "/User-Data-Dir={}",
            local.replace('\\', "/") + "/Microsoft/Edge/User Data"
        );
        assert!(run("C:\\nowhere\\msedge.exe", &[&slash]).is_err());
        assert!(run("C:\\nowhere\\chrome.exe", &["--user-data-dir"]).is_err());
        assert!(run("C:\\nowhere\\chrome.exe", &["--user-data-dir=..\\x"]).is_err());
        assert!(run("C:\\nowhere\\firefox.exe", &["-P", "default"]).is_err());
    }

    #[test]
    fn no_remote_debugging_on_the_agent_profile() {
        let chrome = "C:\\nowhere\\chrome.exe";
        assert!(run(chrome, &["--remote-debugging-port=9222"]).is_err());
        let agent = format!("--user-data-dir={}", root().join("chrome").display());
        assert!(run(chrome, &["--remote-debugging-pipe", &agent]).is_err());
        assert!(run(
            chrome,
            &["--remote-debugging-port=9222", "--user-data-dir=C:\\x"]
        )
        .is_ok());
    }

    #[test]
    fn agent_profile_takes_only_pages_and_window_switches() {
        let chrome = "C:\\nowhere\\chrome.exe";
        let page = "https://example.com";
        assert!(run(chrome, &["--new-window", "--app=https://example.com", page]).is_ok());
        for bad in [
            "--log-net-log=C:\\x.json",
            "--load-extension=C:\\x",
            "/proxy-server=127.0.0.1:1",
            "--single-argument",
        ] {
            assert!(run(chrome, &[bad]).is_err(), "{bad}");
        }
        assert!(run(chrome, &["--load-extension=C:\\x", "--user-data-dir=C:\\x"]).is_ok());
        // A relative directory that resolves into the agent profile.
        let args = [
            "--user-data-dir=chrome".to_string(),
            "--remote-debugging-port=9222".to_string(),
        ];
        let cwd = root().to_string_lossy().into_owned();
        assert!(prepare(chrome, &args, Some(&cwd), &root(), true, false).is_err());
        let share = "--user-data-dir=\\\\localhost\\C$\\x";
        assert!(run(chrome, &[share]).is_err());
        let spaced = run("C:\\nowhere\\firefox.exe", &[" -profile", "C:\\x"]).unwrap();
        assert!(!spaced.command_line.contains("\" -profile\""));
        let two = ["-profile", "C:\\x", "-profile", "C:\\y"];
        assert!(run("C:\\nowhere\\firefox.exe", &two).is_err());
    }

    #[test]
    fn handoff_targets_are_refused() {
        for exe in [
            "explorer.exe",
            "wt",
            "operguard",
            "C:\\nowhere\\Code.exe",
            "ms-settings:display",
        ] {
            assert!(run(exe, &[]).is_err(), "{exe} must be refused");
        }
        assert!(run("cmd.exe", &["/c", "operguard request --reason x"]).is_err());
        assert!(run("C:\\x\\panefly.exe", &["sandbox", "view"]).is_err());
    }

    #[test]
    fn updater_stubs_brokers_and_slashes_are_seen_through() {
        for args in [
            &["--processStart", "Discord.exe"][..],
            &["--processStart=slack.exe"],
            &["/processStartAndWait:Teams.exe"],
        ] {
            assert!(run("C:\\Apps\\Update.exe", args).is_err(), "{args:?}");
        }
        assert!(is_packaged(
            "C:/Users/x/AppData/Local/Microsoft/WindowsApps/a.exe"
        ));
        assert!(is_broker("C:\\Windows\\System32\\OpenWith.exe"));
        assert!(!is_broker("C:\\Windows\\System32\\notepad.exe"));
        assert!(run("OpenWith.exe", &[]).is_err());
    }

    #[test]
    fn store_apps_are_refused_and_documents_get_a_stand_in() {
        assert!(run("C:\\Program Files\\WindowsApps\\x\\Notepad.exe", &[]).is_err());
        let text = stand_in(Path::new("C:\\x\\a.TXT")).unwrap();
        assert!(text.to_ascii_lowercase().ends_with("notepad.exe"));
        assert!(stand_in(Path::new("C:\\x\\a.unknown")).is_err());
    }

    #[test]
    fn console_programs_run_in_classic_conhost() {
        let p = run("cmd.exe", &["/c", "echo hi"]).unwrap();
        assert!(p.command_line.to_ascii_lowercase().contains("conhost.exe"));
        let gui = run("C:\\Windows\\System32\\win32calc.exe", &[]).unwrap();
        assert!(!gui
            .command_line
            .to_ascii_lowercase()
            .contains("conhost.exe"));
        let piped = prepare("cmd.exe", &[], None, &root(), false, false).unwrap();
        assert!(!piped
            .command_line
            .to_ascii_lowercase()
            .contains("conhost.exe"));
    }

    #[test]
    fn shells_may_not_open_a_browser() {
        for args in [
            &["/c", "start https://example.com"][..],
            &["/c", "start", "\"\"", "chrome"],
            &["/c", "cd . && chrome.exe"],
            &["-NoProfile", "-Command", "Start-Process chrome"],
            &[
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                "Start-Process chrome",
            ],
            &["-Command", "cmd /c start https://example.com"],
            &["/c", "cmd", "/c", "start", "chrome"],
            &["/c", "start microsoft-edge:https://example.com"],
            &[
                "/c",
                "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
                "https://example.com",
            ],
            &[
                "/c",
                "\"C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe\" https://example.com",
            ],
            &[
                "-Command",
                "& 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe'",
            ],
            &[
                "/c",
                "start \"\" \"C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe\"",
            ],
        ] {
            assert!(run("cmd.exe", args).is_err(), "{args:?} must be refused");
        }
        for args in [
            &["/c", "curl https://example.com"][..],
            &["/c", "npm start"],
            &["/c", "git", "commit", "-m", "chrome fix"],
            &["/c", "git commit -m \"chrome fix\""],
            &["/c", "tasklist /fi \"imagename eq chrome.exe\""],
        ] {
            assert!(run("cmd.exe", args).is_ok(), "{args:?} must be allowed");
        }
    }

    #[test]
    fn indirect_profile_tricks_are_refused_or_isolated() {
        assert!(run("cmd.exe", &["/c", "& 'C:\\x\\operguard.exe' request"]).is_err());
        assert!(run("C:\\nowhere\\Telegram.exe", &["--user-data-dir=C:\\x"]).is_err());
        let p = run("C:\\nowhere\\chrome.exe", &["--", "--user-data-dir=C:\\x"]).unwrap();
        assert!(p.agent_profile);
    }

    #[test]
    fn batch_arguments_keep_cmd_metacharacters_quoted() {
        assert_eq!(
            batch_line("C:\\a b\\x.cmd", &["c d".into(), "e&f".into()]).unwrap(),
            "\"C:\\a b\\x.cmd\" \"c d\" \"e&f\""
        );
        assert!(batch_line("x.cmd", &["%PATH%".into()]).is_err());
    }

    #[test]
    fn quoting_keeps_spaces_and_quotes() {
        assert_eq!(quote("a"), "a");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote(""), "\"\"");
    }
}
