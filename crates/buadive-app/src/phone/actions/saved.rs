//! Commands the user kept, shared by every phone.
use anyhow::{Context, Result, ensure};
use buadive_core::DEVICE;
use std::path::{Path, PathBuf};

const MOST: usize = 100;
const LONGEST: usize = 500;

pub fn path() -> PathBuf {
    buadive_core::AppConfig::config_path().with_file_name("saved-commands.json")
}

pub fn read(path: &Path) -> Result<Vec<String>> {
    let failed = || format!("Couldn't read your saved commands on the {DEVICE}.");
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw).with_context(failed),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(failed),
    }
}

/// What will be stored: trimmed, without empty ones.
pub fn check(items: Vec<String>) -> Result<Vec<String>> {
    let items: Vec<String> = items.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).map(str::to_owned).collect();
    ensure!(items.len() <= MOST, "You can save up to {MOST} commands. Delete one first.");
    ensure!(items.iter().all(|t| t.chars().count() <= LONGEST), "A saved command can have up to {LONGEST} characters.");
    Ok(items)
}

pub fn write(path: &Path, items: &[String]) -> Result<()> {
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = WRITING.lock();
    let stage = path.with_extension("json.new");
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&stage, serde_json::to_vec_pretty(items)?)?;
    Ok(std::fs::rename(stage, path)?)
}

#[test]
fn saved_commands_survive_and_bad_ones_are_refused() {
    let dir = std::env::temp_dir().join(format!("buadive-saved-{}", buadive_core::Uuid::new_v4()));
    let file = dir.join("saved-commands.json");
    assert!(read(&file).unwrap().is_empty());
    let items = check(vec![" Open my calendar ".into(), "  ".into(), "Åpne \"Mail\"".into()]).unwrap();
    assert_eq!(items, ["Open my calendar", "Åpne \"Mail\""]);
    write(&file, &items).unwrap();
    write(&file, &items[1..]).unwrap();
    assert_eq!(read(&file).unwrap(), items[1..]);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing half-written stays");
    std::fs::write(&file, "[\"cut o").unwrap();
    assert!(read(&file).is_err(), "a damaged list is not an empty one");
    assert!(check(vec!["a".into(); MOST]).is_ok() && check(vec!["a".into(); MOST + 1]).is_err());
    assert!(check(vec!["å".repeat(LONGEST)]).is_ok() && check(vec!["å".repeat(LONGEST + 1)]).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
