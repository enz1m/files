// Open in Terminal.
//
// The folder is passed as the working directory, and for `enzim-terminal`
// (`dev.enzim.Terminal`) also as `--working-directory=<folder>` so Terminal
// opens a new session there instead of only restoring persisted tabs in `$HOME`.
// Neither form goes through a shell or allows a leading `-` in a folder name to
// be parsed as an option. The terminal is the configured command, else
// `$ENZUI_TERMINAL`, else the first installed of [`CANDIDATES`]. Inside a
// Flatpak sandbox, host terminals are resolved under `/run/host` and launched
// via `/usr/bin/flatpak-spawn --host`. Launches go through
// [`enzui_services::detached_launch`], which reports an immediate failure.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use enzui_services::detached_launch::{self, DetachedLaunch};

use crate::exe_resolver::SearchPath;

// Known terminals, in preference order, with the fixed arguments that make
// them open one window in the working directory.
pub(crate) const CANDIDATES: &[(&str, &[&str])] = &[
    ("xdg-terminal-exec", &[]),
    ("enzim-terminal", &[]),
    ("dev.enzim.Terminal", &[]),
    ("kgx", &[]),
    ("gnome-terminal", &[]),
    ("konsole", &[]),
    ("xfce4-terminal", &[]),
    ("foot", &[]),
    ("alacritty", &[]),
    ("kitty", &[]),
    ("wezterm", &["start"]),
    ("xterm", &[]),
];

const INSTALLED_ENZIM_TERMINAL: &str = "/usr/lib/enzimos-desktop/apps/enzim-terminal";
const FLATPAK_SPAWN: &str = "/usr/bin/flatpak-spawn";
const FLATPAK_HOST_ROOT: &str = "/run/host";
const MAX_SYMLINK_HOPS: usize = 40;
const HOST_SEARCH_DIRS: &[&str] = &[
    "/usr/local/bin",
    "/usr/bin",
    "/usr/lib/enzimos-desktop/apps",
    "/var/lib/flatpak/exports/bin",
];

// Whether the terminal runs directly or on the host via `flatpak-spawn --host`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchMode {
    Direct,
    FlatpakHost,
}

// A resolved terminal launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalPlan {
    pub(crate) name: String,
    pub(crate) executable: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) mode: LaunchMode,
}

// The search path captured once, like the rest of the app's helpers.
fn search_path() -> &'static SearchPath {
    static SEARCH: OnceLock<SearchPath> = OnceLock::new();
    SEARCH.get_or_init(SearchPath::from_env)
}

fn sandboxed() -> bool {
    Path::new("/.flatpak-info").exists()
}

fn host_search_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    host_search_dirs_for(home.as_deref())
}

fn host_search_dirs_for(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = HOST_SEARCH_DIRS.iter().map(PathBuf::from).collect();
    if let Some(home) = home.filter(|home| home.is_absolute()) {
        dirs.insert(0, home.join(".local/bin"));
        dirs.insert(4, home.join(".local/share/flatpak/exports/bin"));
    }
    dirs
}

// Resolve the terminal to launch: the configured command, else `$ENZUI_TERMINAL`,
// else the first installed candidate.
pub(crate) fn plan(configured: &str) -> Result<TerminalPlan, String> {
    let env_terminal = std::env::var("ENZUI_TERMINAL").ok();
    if sandboxed() {
        plan_flatpak_host(
            Path::new(FLATPAK_HOST_ROOT),
            &host_search_dirs(),
            env_terminal.as_deref(),
            configured,
        )
    } else {
        plan_direct(search_path(), env_terminal.as_deref(), configured)
    }
}

#[cfg(test)]
pub(crate) fn plan_with(search: &SearchPath, configured: &str) -> Result<TerminalPlan, String> {
    plan_direct(search, None, configured)
}

fn plan_direct(
    search: &SearchPath,
    env_terminal: Option<&str>,
    configured: &str,
) -> Result<TerminalPlan, String> {
    plan_with_resolver(
        LaunchMode::Direct,
        env_terminal,
        configured,
        |program| resolve_direct(search, program),
        is_executable,
    )
}

fn plan_flatpak_host(
    host_root: &Path,
    host_dirs: &[PathBuf],
    env_terminal: Option<&str>,
    configured: &str,
) -> Result<TerminalPlan, String> {
    plan_with_resolver(
        LaunchMode::FlatpakHost,
        env_terminal,
        configured,
        |program| resolve_host(host_root, host_dirs, program),
        |path| is_host_executable(host_root, path),
    )
}

fn plan_with_resolver(
    mode: LaunchMode,
    env_terminal: Option<&str>,
    configured: &str,
    resolve_program: impl Fn(&str) -> Option<PathBuf>,
    check_abs: impl Fn(&Path) -> bool,
) -> Result<TerminalPlan, String> {
    let mut tokens = configured.split_whitespace();
    if let Some(program) = tokens.next() {
        let executable = resolve_program(program).ok_or_else(|| {
            crate::i18n::format(
                "files-the-terminal-command-program-was-not-1d4e3d9d",
                &[("program", (program).to_owned())],
            )
        })?;
        return Ok(TerminalPlan {
            name: program.to_owned(),
            executable,
            args: tokens.map(OsString::from).collect(),
            mode,
        });
    }
    if let Some(raw) = env_terminal.map(str::trim).filter(|raw| !raw.is_empty()) {
        let mut env_tokens = raw.split_whitespace();
        if let Some(program) = env_tokens.next()
            && let Some(executable) = resolve_program(program)
        {
            return Ok(TerminalPlan {
                name: program.to_owned(),
                executable,
                args: env_tokens.map(OsString::from).collect(),
                mode,
            });
        }
    }
    CANDIDATES
        .iter()
        .find_map(|(program, args)| {
            let executable = resolve_program(program).or_else(|| {
                (*program == "enzim-terminal")
                    .then(|| PathBuf::from(INSTALLED_ENZIM_TERMINAL))
                    .filter(|path| check_abs(path))
            })?;
            Some(TerminalPlan {
                name: (*program).to_owned(),
                executable,
                args: args.iter().map(OsString::from).collect(),
                mode,
            })
        })
        .ok_or_else(|| {
            crate::i18n::tr(
                "No terminal was found. Install one, or set a terminal command in Settings.",
            )
            .to_owned()
        })
}

// A bare program name on the search path, or an absolute path; a relative
// path with a separator is refused rather than resolved against each entry.
fn resolve_direct(search: &SearchPath, program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() {
        return is_executable(path).then(|| path.to_path_buf());
    }
    if program.contains('/') {
        return None;
    }
    search.resolve(program)
}

fn resolve_host(host_root: &Path, host_dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() {
        return is_host_executable(host_root, path).then(|| path.to_path_buf());
    }
    if program.contains('/') {
        return None;
    }
    host_dirs
        .iter()
        .map(|dir| dir.join(program))
        .find(|candidate| is_host_executable(host_root, candidate))
}

// Paths shadowed by the Flatpak runtime's own `/usr`, `/bin`, `/lib`, `/etc`.
fn is_runtime_shadowed(path: &Path) -> bool {
    matches!(
        path.components().nth(1),
        Some(Component::Normal(top))
            if matches!(
                top.to_str(),
                Some("usr" | "bin" | "sbin" | "lib" | "lib64" | "etc")
            )
    )
}

fn map_host_to_sandbox(host_root: &Path, host_path: &Path) -> Option<PathBuf> {
    let relative = host_path.strip_prefix("/").ok()?;
    let via_host_root = host_root.join(relative);
    if is_runtime_shadowed(host_path) {
        Some(via_host_root)
    } else if std::fs::symlink_metadata(host_path).is_ok() {
        Some(host_path.to_path_buf())
    } else {
        Some(via_host_root)
    }
}

fn push_components_reversed(target: &Path, stack: &mut Vec<OsString>) {
    let mut parts: Vec<OsString> = target
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_os_string()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect();
    parts.reverse();
    stack.extend(parts);
}

// Resolves symlinks manually so absolute host links (for example
// `/usr/bin/x-terminal-emulator -> /etc/alternatives/... -> /usr/bin/alacritty`
// or `~/.local/bin/term -> /usr/lib/...`) stay mapped through `host_root`
// instead of resolving into the Flatpak runtime root.
fn resolve_host_sandbox_path(host_root: &Path, host_path: &Path) -> Option<PathBuf> {
    if !host_path.is_absolute() {
        return None;
    }
    let mut pending = Vec::new();
    push_components_reversed(host_path, &mut pending);
    let mut resolved = PathBuf::from("/");
    let mut hops = 0usize;

    while let Some(part) = pending.pop() {
        if part == ".." {
            resolved.pop();
            continue;
        }
        resolved.push(&part);
        let sandbox = map_host_to_sandbox(host_root, &resolved)?;
        let meta = std::fs::symlink_metadata(&sandbox).ok()?;
        if meta.file_type().is_symlink() {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return None;
            }
            let target = std::fs::read_link(&sandbox).ok()?;
            if target.is_absolute() {
                resolved = PathBuf::from("/");
            } else {
                resolved.pop();
            }
            push_components_reversed(&target, &mut pending);
        }
    }

    map_host_to_sandbox(host_root, &resolved)
}

fn is_host_executable(host_root: &Path, host_path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    resolve_host_sandbox_path(host_root, host_path)
        .and_then(|sandbox| std::fs::symlink_metadata(sandbox).ok())
        .is_some_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn host_folder_path(folder: &Path) -> PathBuf {
    let host_root = Path::new(FLATPAK_HOST_ROOT);
    if folder == host_root {
        return PathBuf::from("/");
    }
    if let Ok(rest) = folder.strip_prefix(host_root) {
        return Path::new("/").join(rest);
    }
    folder.to_path_buf()
}

fn needs_working_directory_flag(plan: &TerminalPlan) -> bool {
    let is_enzim_terminal = plan
        .executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "enzim-terminal" | "dev.enzim.Terminal"));
    if !is_enzim_terminal {
        return false;
    }
    use std::os::unix::ffi::OsStrExt;
    !plan.args.iter().any(|arg| {
        arg == "--working-directory"
            || arg.as_bytes().starts_with(b"--working-directory=")
    })
}

fn prefixed_path_arg(prefix: &str, folder: &Path) -> OsString {
    let mut arg = OsString::from(prefix);
    arg.push(folder.as_os_str());
    arg
}

fn launch_request(plan: &TerminalPlan, folder: &Path) -> DetachedLaunch {
    let effective_folder = match plan.mode {
        LaunchMode::Direct => folder.to_path_buf(),
        LaunchMode::FlatpakHost => host_folder_path(folder),
    };
    let mut terminal_args = plan.args.clone();
    if needs_working_directory_flag(plan) {
        terminal_args.push(prefixed_path_arg("--working-directory=", &effective_folder));
    }
    match plan.mode {
        LaunchMode::Direct => DetachedLaunch::new(&plan.executable, &effective_folder)
            .args(terminal_args)
            .envs(std::env::vars_os()),
        LaunchMode::FlatpakHost => DetachedLaunch::new(FLATPAK_SPAWN, Path::new("/"))
            .arg("--host")
            .arg(prefixed_path_arg("--directory=", &effective_folder))
            .arg("--")
            .arg(&plan.executable)
            .args(terminal_args)
            .envs(std::env::vars_os()),
    }
}

// Launches `plan` in `folder`, blocking for the settle window; call off the UI
// thread. The terminal inherits the session environment.
pub(crate) fn launch(plan: &TerminalPlan, folder: &Path) -> Result<(), String> {
    let request = launch_request(plan, folder);
    detached_launch::launch(&request)
        .map(|_| ())
        .map_err(|error| {
            crate::i18n::format(
                "files-could-not-open-here-error-4c123900",
                &[
                    ("arg0", (plan.name).clone()),
                    ("error", (error).to_string()),
                ],
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use enzui_test_support::test_scratch::ScratchDir;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn write_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn direct_plan_finds_enzim_terminal_and_passes_working_directory_flag() {
        let scratch = ScratchDir::new("terminal-direct-enzim");
        let bin = scratch.path().join("bin");
        let exe = bin.join("enzim-terminal");
        write_executable(&exe);

        let search = SearchPath::new(vec![bin]);
        let plan = plan_with(&search, "").expect("should resolve enzim-terminal");
        assert_eq!(plan.name, "enzim-terminal");
        assert_eq!(plan.executable, exe);
        assert_eq!(plan.mode, LaunchMode::Direct);

        let folder = Path::new("/tmp/-project");
        let req = launch_request(&plan, folder);
        assert_eq!(req.executable(), exe.as_path());
        assert_eq!(req.working_directory(), folder);
        assert_eq!(
            req.argv(),
            &[OsString::from("--working-directory=/tmp/-project")]
        );
    }

    #[test]
    fn direct_plan_respects_env_terminal_and_falls_back_when_missing() {
        let scratch = ScratchDir::new("terminal-env");
        let bin = scratch.path().join("bin");
        let custom = scratch.path().join("opt/enzim-terminal");
        let fallback = bin.join("foot");
        write_executable(&custom);
        write_executable(&fallback);

        let search = SearchPath::new(vec![bin]);
        let plan = plan_direct(&search, custom.to_str(), "").expect("should use ENZUI_TERMINAL");
        assert_eq!(plan.executable, custom);
        assert!(needs_working_directory_flag(&plan));

        let missing = scratch.path().join("missing/terminal");
        let plan =
            plan_direct(&search, missing.to_str(), "").expect("should fall back to candidates");
        assert_eq!(plan.name, "foot");
        assert_eq!(plan.executable, fallback);
        assert!(!needs_working_directory_flag(&plan));
    }

    #[test]
    fn configured_enzim_terminal_does_not_duplicate_working_directory_flag() {
        let scratch = ScratchDir::new("terminal-configured");
        let bin = scratch.path().join("bin");
        let exe = bin.join("enzim-terminal");
        write_executable(&exe);

        let search = SearchPath::new(vec![bin]);
        let plan = plan_with(&search, "enzim-terminal --working-directory=/custom")
            .expect("should resolve configured enzim-terminal");
        let req = launch_request(&plan, Path::new("/tmp/other"));
        assert_eq!(
            req.argv(),
            &[OsString::from("--working-directory=/custom")]
        );
    }

    #[test]
    fn flatpak_host_plan_resolves_under_host_root_and_wraps_with_flatpak_spawn() {
        let scratch = ScratchDir::new("terminal-flatpak-host");
        let host_root = scratch.path().join("run-host");
        write_executable(&host_root.join("usr/bin/enzim-terminal"));

        let host_dirs = vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/usr/lib/enzimos-desktop/apps"),
        ];
        let plan = plan_flatpak_host(&host_root, &host_dirs, None, "")
            .expect("should resolve host enzim-terminal");
        assert_eq!(plan.name, "enzim-terminal");
        assert_eq!(plan.executable, PathBuf::from("/usr/bin/enzim-terminal"));
        assert_eq!(plan.mode, LaunchMode::FlatpakHost);

        let folder = Path::new("/home/user/Documents");
        let req = launch_request(&plan, folder);
        assert_eq!(req.executable(), Path::new(FLATPAK_SPAWN));
        assert_eq!(req.working_directory(), Path::new("/"));
        assert_eq!(
            req.argv(),
            &[
                OsString::from("--host"),
                OsString::from("--directory=/home/user/Documents"),
                OsString::from("--"),
                OsString::from("/usr/bin/enzim-terminal"),
                OsString::from("--working-directory=/home/user/Documents"),
            ]
        );
    }

    #[test]
    fn flatpak_host_plan_falls_back_to_installed_desktop_app_path() {
        let scratch = ScratchDir::new("terminal-flatpak-fallback");
        let host_root = scratch.path().join("run-host");
        write_executable(&host_root.join("usr/lib/enzimos-desktop/apps/enzim-terminal"));

        let host_dirs = vec![PathBuf::from("/usr/bin")];
        let plan = plan_flatpak_host(&host_root, &host_dirs, None, "")
            .expect("should fall back to installed desktop terminal path");
        assert_eq!(
            plan.executable,
            PathBuf::from(INSTALLED_ENZIM_TERMINAL)
        );
        assert_eq!(plan.mode, LaunchMode::FlatpakHost);
    }

    #[test]
    fn flatpak_host_resolves_absolute_and_chained_symlinks_under_host_root() {
        let scratch = ScratchDir::new("terminal-flatpak-symlinks");
        let host_root = scratch.path().join("run-host");
        let home = scratch.path().join("home");

        // Chained absolute symlinks under shadowed `/usr` and `/etc`:
        // `/usr/bin/x-terminal-emulator -> /etc/alternatives/x-terminal-emulator -> /usr/bin/alacritty`
        write_executable(&host_root.join("usr/bin/alacritty"));
        std::fs::create_dir_all(host_root.join("etc/alternatives")).unwrap();
        symlink(
            "/usr/bin/alacritty",
            host_root.join("etc/alternatives/x-terminal-emulator"),
        )
        .unwrap();
        symlink(
            "/etc/alternatives/x-terminal-emulator",
            host_root.join("usr/bin/x-terminal-emulator"),
        )
        .unwrap();

        // User-home symlink pointing into a runtime-shadowed host `/usr/lib/...` target:
        write_executable(&host_root.join("usr/lib/enzimos-desktop/apps/enzim-terminal"));
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        symlink(
            "/usr/lib/enzimos-desktop/apps/enzim-terminal",
            home.join(".local/bin/my-term"),
        )
        .unwrap();

        // Symlink loop must fail cleanly instead of spinning:
        symlink("/usr/bin/loop-b", host_root.join("usr/bin/loop-a")).unwrap();
        symlink("/usr/bin/loop-a", host_root.join("usr/bin/loop-b")).unwrap();

        assert!(is_host_executable(
            &host_root,
            Path::new("/usr/bin/x-terminal-emulator")
        ));
        assert!(is_host_executable(
            &host_root,
            &home.join(".local/bin/my-term")
        ));
        assert!(!is_host_executable(
            &host_root,
            Path::new("/usr/bin/loop-a")
        ));

        let host_dirs = host_search_dirs_for(Some(&home));
        assert!(host_dirs.contains(&home.join(".local/bin")));
        let plan = plan_flatpak_host(&host_root, &host_dirs, None, "my-term --flag")
            .expect("should resolve ~/.local/bin symlink to host target");
        assert_eq!(plan.executable, home.join(".local/bin/my-term"));
        assert_eq!(plan.args, vec![OsString::from("--flag")]);
    }

    #[test]
    fn flatpak_host_translates_run_host_folders() {
        assert_eq!(host_folder_path(Path::new("/run/host")), PathBuf::from("/"));
        assert_eq!(
            host_folder_path(Path::new("/run/host/etc")),
            PathBuf::from("/etc")
        );
        assert_eq!(
            host_folder_path(Path::new("/run/host/usr/local/share")),
            PathBuf::from("/usr/local/share")
        );
        assert_eq!(
            host_folder_path(Path::new("/run/host2/etc")),
            PathBuf::from("/run/host2/etc")
        );
        assert_eq!(
            host_folder_path(Path::new("/home/user/Documents")),
            PathBuf::from("/home/user/Documents")
        );

        let plan = TerminalPlan {
            name: "enzim-terminal".into(),
            executable: PathBuf::from("/usr/bin/enzim-terminal"),
            args: Vec::new(),
            mode: LaunchMode::FlatpakHost,
        };
        let req = launch_request(&plan, Path::new("/run/host/etc"));
        assert_eq!(
            req.argv(),
            &[
                OsString::from("--host"),
                OsString::from("--directory=/etc"),
                OsString::from("--"),
                OsString::from("/usr/bin/enzim-terminal"),
                OsString::from("--working-directory=/etc"),
            ]
        );
    }

    #[test]
    fn spaces_leading_dash_and_non_utf8_folders_survive_both_modes() {
        let raw_folder = PathBuf::from(OsString::from_vec(
            b"/run/host/tmp/-weird folder \xff".to_vec(),
        ));
        let translated_folder = PathBuf::from(OsString::from_vec(
            b"/tmp/-weird folder \xff".to_vec(),
        ));

        let direct_plan = TerminalPlan {
            name: "enzim-terminal".into(),
            executable: PathBuf::from("/usr/bin/enzim-terminal"),
            args: Vec::new(),
            mode: LaunchMode::Direct,
        };
        let direct_req = launch_request(&direct_plan, &raw_folder);
        assert_eq!(direct_req.working_directory(), raw_folder.as_path());
        assert_eq!(
            direct_req.argv(),
            &[OsString::from_vec(
                b"--working-directory=/run/host/tmp/-weird folder \xff".to_vec()
            )]
        );

        let host_plan = TerminalPlan {
            mode: LaunchMode::FlatpakHost,
            ..direct_plan
        };
        let host_req = launch_request(&host_plan, &raw_folder);
        assert_eq!(host_req.executable(), Path::new(FLATPAK_SPAWN));
        assert_eq!(host_req.working_directory(), Path::new("/"));
        assert_eq!(
            host_req.argv(),
            &[
                OsString::from("--host"),
                OsString::from_vec(b"--directory=/tmp/-weird folder \xff".to_vec()),
                OsString::from("--"),
                OsString::from("/usr/bin/enzim-terminal"),
                OsString::from_vec(b"--working-directory=/tmp/-weird folder \xff".to_vec()),
            ]
        );
        assert_eq!(host_folder_path(&raw_folder), translated_folder);
    }

    #[test]
    fn flatpak_host_custom_command_and_env_terminal_preserve_args() {
        let scratch = ScratchDir::new("terminal-flatpak-custom");
        let host_root = scratch.path().join("run-host");
        write_executable(&host_root.join("usr/bin/kitty"));
        write_executable(&host_root.join("usr/bin/foot"));
        let host_dirs = vec![PathBuf::from("/usr/bin")];

        let custom_plan = plan_flatpak_host(
            &host_root,
            &host_dirs,
            Some("/usr/bin/foot --app-id=env"),
            "kitty --single-instance --title=Work",
        )
        .expect("configured command should take precedence over ENZUI_TERMINAL");
        assert_eq!(custom_plan.executable, PathBuf::from("/usr/bin/kitty"));
        let custom_req = launch_request(&custom_plan, Path::new("/run/host/etc"));
        assert_eq!(
            custom_req.argv(),
            &[
                OsString::from("--host"),
                OsString::from("--directory=/etc"),
                OsString::from("--"),
                OsString::from("/usr/bin/kitty"),
                OsString::from("--single-instance"),
                OsString::from("--title=Work"),
            ]
        );

        let env_plan = plan_flatpak_host(
            &host_root,
            &host_dirs,
            Some("/usr/bin/foot --app-id=env"),
            "",
        )
        .expect("ENZUI_TERMINAL should be used when configured command is empty");
        assert_eq!(env_plan.executable, PathBuf::from("/usr/bin/foot"));
        assert_eq!(env_plan.args, vec![OsString::from("--app-id=env")]);
        let env_req = launch_request(&env_plan, Path::new("/home/user/work"));
        assert_eq!(
            env_req.argv(),
            &[
                OsString::from("--host"),
                OsString::from("--directory=/home/user/work"),
                OsString::from("--"),
                OsString::from("/usr/bin/foot"),
                OsString::from("--app-id=env"),
            ]
        );
    }
}
