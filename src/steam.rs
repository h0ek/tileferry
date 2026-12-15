use crate::keyvalues;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{self, Receiver};
use std::thread;

#[derive(Debug, Clone)]
pub struct SteamGame {
    pub appid: u32,
    pub name: String,
    pub library: PathBuf,
    pub icon: Option<PathBuf>,
}

pub fn scan_games() -> io::Result<Vec<SteamGame>> {
    let roots = steam_roots()?;
    let mut libraries = BTreeSet::new();
    for root in &roots {
        if root.join("steamapps").is_dir() {
            libraries.insert(root.clone());
        }
        let folders = root.join("steamapps/libraryfolders.vdf");
        if folders.is_file() && is_native(&folders) {
            match read_vdf(&folders).and_then(|raw| library_folders(&raw)) {
                Ok(paths) => libraries.extend(paths),
                Err(error) => {
                    crate::diagnostics::log(0, &format!("Cannot read Steam libraries: {error}"))
                }
            }
        }
    }

    let mut games = BTreeMap::new();
    for library in libraries {
        let steamapps = library.join("steamapps");
        if !is_native(&steamapps) {
            continue;
        }
        let entries = match fs::read_dir(&steamapps) {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.starts_with("appmanifest_") || !name.ends_with(".acf") {
                continue;
            }
            if is_native(&path)
                && let Ok(mut game) = read_vdf(&path).and_then(|raw| manifest(&raw, &library))
                && !is_utility(&game.name)
            {
                game.icon = find_icon(game.appid, &roots);
                games.insert(game.appid, game);
            }
        }
    }

    let mut games: Vec<_> = games.into_values().collect();
    games.sort_by_key(|game| game.name.to_lowercase());
    Ok(games)
}

pub fn launch(appid: u32, silent: bool) -> io::Result<Receiver<io::Result<ExitStatus>>> {
    let mut command = Command::new("steam");
    if silent {
        command.arg("-silent");
    }
    let mut child = command.arg("-applaunch").arg(appid.to_string()).spawn()?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(child.wait());
    });
    Ok(receiver)
}

fn steam_roots() -> io::Result<Vec<PathBuf>> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| io::Error::other("absolute HOME is not set"))?;
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let mut roots = vec![
        data_home.join("Steam"),
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
    ];
    roots.retain(|root| is_native(root));
    Ok(roots)
}

fn is_native(path: &Path) -> bool {
    fn is_flatpak(path: &Path) -> bool {
        path.ancestors()
            .any(|parent| parent.ends_with(".var/app/com.valvesoftware.Steam"))
    }
    path.is_absolute()
        && !is_flatpak(path)
        && !path
            .canonicalize()
            .is_ok_and(|resolved| is_flatpak(&resolved))
}

fn find_icon(appid: u32, roots: &[PathBuf]) -> Option<PathBuf> {
    for root in roots {
        let cache = root.join("appcache/librarycache");
        for extension in ["jpg", "jpeg", "png"] {
            let path = cache.join(format!("{appid}_icon.{extension}"));
            if path.is_file() {
                return Some(path);
            }
        }

        let nested = cache.join(appid.to_string());
        let entries = match fs::read_dir(nested) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if stem.len() == 40
                && stem.chars().all(|value| value.is_ascii_hexdigit())
                && matches!(extension.as_str(), "jpg" | "jpeg" | "png")
            {
                return Some(path);
            }
        }
    }
    None
}

fn read_vdf(path: &Path) -> io::Result<String> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut raw = String::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Steam metadata exceeds 16 MiB",
        ));
    }
    Ok(raw)
}

fn library_folders(raw: &str) -> io::Result<Vec<PathBuf>> {
    let root = keyvalues::parse(raw)?;
    let folders = keyvalues::get(&root, "libraryfolders")
        .and_then(keyvalues::Value::object)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing Steam libraryfolders object",
            )
        })?;
    Ok(folders
        .iter()
        .filter(|(index, _)| index.parse::<u32>().is_ok())
        .filter_map(|(_, entry)| match entry {
            keyvalues::Value::Text(path) => Some(path.as_str()),
            keyvalues::Value::Object(folder) => {
                keyvalues::get(folder, "path").and_then(keyvalues::Value::text)
            }
        })
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .collect())
}

fn manifest(raw: &str, library: &Path) -> io::Result<SteamGame> {
    let root = keyvalues::parse(raw)?;
    let app = keyvalues::get(&root, "AppState")
        .and_then(keyvalues::Value::object)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing Steam AppState object")
        })?;
    let field = |key| keyvalues::get(app, key).and_then(keyvalues::Value::text);
    let appid = field("appid")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|appid| *appid > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Steam appid"))?;
    let name = field("name")
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Steam game name"))?;

    Ok(SteamGame {
        appid,
        name,
        library: library.to_path_buf(),
        icon: None,
    })
}

fn is_utility(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "steamworks common redistributables"
        || lower.starts_with("proton ")
        || lower.starts_with("steam linux runtime")
        || lower.contains("steam controller configs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_library_formats_including_escaped_paths() {
        let paths = library_folders(
            r#"
            // This entry must not be read
            "LibraryFolders" {
                "0" "/home/steam"
                "1" { "path" "/mnt/Steam \"Games\"" "apps" { "path" "/ignored" } }
                "contentstatsid" "123"
            }"#,
        )
        .unwrap();
        assert_eq!(
            paths,
            [
                PathBuf::from("/home/steam"),
                PathBuf::from("/mnt/Steam \"Games\"")
            ]
        );
    }

    #[test]
    fn reads_manifest_fields_from_app_state_only() {
        let game = manifest(
            r#""AppState" {
            "nested" { "appid" "999" "name" "other" }
            "appid" "42"
            "name" "A \"Quoted\" Game"
        }"#,
            Path::new("/games"),
        )
        .unwrap();
        assert_eq!((game.appid, game.name.as_str()), (42, "A \"Quoted\" Game"));
        assert!(manifest(r#""AppState" { "appid" "42" "#, Path::new("/games")).is_err());
    }
}
