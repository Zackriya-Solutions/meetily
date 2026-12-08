use std::{
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) fn xdg_open(target: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(target);
    if let Some(appdir) = appimage_dir() {
        clean_environment(&mut command, &appdir, |name| env::var_os(name));
    }
    command
}

pub(crate) fn appimage_dir() -> Option<PathBuf> {
    // The extracted AppRun sets APPDIR even without an APPIMAGE variable.
    env::var_os("APPDIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.parent().is_some())
}

#[cfg(target_os = "linux")]
pub(crate) fn open_with(commands: Vec<Command>, appdir: &Path) -> std::io::Result<()> {
    use std::{io, process::Stdio};

    let mut error = io::Error::new(io::ErrorKind::NotFound, "No desktop launcher available");
    for mut command in commands {
        clean_environment(&mut command, appdir, |name| env::var_os(name));
        match command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => {
                error = io::Error::other(format!("Desktop launcher exited with {status}"))
            }
            Err(err) => error = err,
        }
    }
    Err(error)
}

fn clean_environment(command: &mut Command, appdir: &Path, get: impl Fn(&str) -> Option<OsString>) {
    // Keep the user's desktop session and host paths; only AppRun's additions belong to Meetily.
    for name in [
        "PATH",
        "LD_LIBRARY_PATH",
        "XDG_DATA_DIRS",
        "PYTHONPATH",
        "PERLLIB",
        "GSETTINGS_SCHEMA_DIR",
        "GI_TYPELIB_PATH",
        "GIO_EXTRA_MODULES",
        "GTK_PATH",
        "QT_PLUGIN_PATH",
        "GST_PLUGIN_SYSTEM_PATH",
        "GST_PLUGIN_SYSTEM_PATH_1_0",
    ] {
        let Some(value) = get(name) else { continue };
        if !env::split_paths(&value).any(|path| path.starts_with(appdir)) {
            continue;
        }
        let host_paths = env::split_paths(&value)
            .filter(|path| !path.as_os_str().is_empty() && !path.starts_with(appdir));
        let filtered = env::join_paths(host_paths).expect("paths came from split_paths");
        if filtered.is_empty() {
            command.env_remove(name);
        } else {
            command.env(name, filtered);
        }
    }

    for name in [
        "PYTHONHOME",
        "GTK_DATA_PREFIX",
        "GTK_EXE_PREFIX",
        "GTK_IM_MODULE_FILE",
        "GDK_PIXBUF_MODULE_FILE",
    ] {
        if get(name).is_some_and(|value| Path::new(&value).starts_with(appdir)) {
            command.env_remove(name);
            if name == "GTK_DATA_PREFIX" {
                // The same GTK hook forces these for Meetily, not the host desktop.
                command.env_remove("GDK_BACKEND").env_remove("GTK_THEME");
            }
        }
    }
    command.env_remove("APPDIR").env_remove("APPIMAGE");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_loads_host_paths_and_keeps_desktop_session() {
        let supplied = [
            (
                "PATH",
                "/opt/Meetily App/usr/bin/:/opt/Meetily App-tools:/usr/bin",
            ),
            ("LD_LIBRARY_PATH", "/opt/Meetily App/usr/lib/:/host/lib:"),
            ("XDG_DATA_DIRS", "/opt/Meetily App//usr/share:/usr/share"),
            ("QT_PLUGIN_PATH", "/opt/Meetily App/usr/qt/plugins:"),
            ("GSETTINGS_SCHEMA_DIR", "/host/schemas"),
            ("GTK_DATA_PREFIX", "/opt/Meetily App"),
            ("GTK_THEME", "Adwaita:dark"),
            ("GDK_BACKEND", "x11"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("APPDIR", "/opt/Meetily App"),
        ];
        let mut child = Command::new("/bin/sh");
        child.env_clear().envs(supplied).args([
            "-c",
            "printf '%s\\n' \"$PATH\" \"$LD_LIBRARY_PATH\" \"$XDG_DATA_DIRS\" \
             \"$GSETTINGS_SCHEMA_DIR\" \"$WAYLAND_DISPLAY\" \"$DBUS_SESSION_BUS_ADDRESS\"; \
             test -z \"${QT_PLUGIN_PATH+x}${GTK_DATA_PREFIX+x}${GTK_THEME+x}${GDK_BACKEND+x}${APPDIR+x}\"",
        ]);
        clean_environment(&mut child, Path::new("/opt/Meetily App"), |name| {
            supplied
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        });
        let output = child.output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "/opt/Meetily App-tools:/usr/bin\n/host/lib\n/usr/share\n/host/schemas\nwayland-1\n\
             unix:path=/run/user/1000/bus\n"
        );
    }
}
