use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
};

// The other Laravel requirements (such as DOM and PDO) are built into PHP for Windows.
const EXTENSIONS: &[&str] = &[
    "curl",
    "fileinfo",
    "mbstring",
    "openssl",
    "pdo_mysql",
    "pdo_sqlite",
    "sqlite3",
    "zip",
];

pub fn bundled_extensions(php: &Path) -> impl Iterator<Item = &'static str> {
    EXTENSIONS
        .iter()
        .copied()
        .filter(move |name| php.join("ext").join(format!("php_{name}.dll")).is_file())
}

pub fn extensions(php: &Path, mut ini: String) -> String {
    for name in bundled_extensions(php) {
        ini.push_str(&format!("extension={name}\n"));
    }
    ini
}

pub fn cli_defaults(php: &Path) -> String {
    // PHP_BINARY is an INI constant on PHP for Windows. Windows resolves php.exe/..
    // before opening a DLL, so extensions stay beside the CLI even after moving Volt.
    extensions(php, "extension_dir=PHP_BINARY \"/../ext\"\n".into())
}

pub fn has_cli_ini(php: &Path) -> bool {
    existing_cli_ini(php).unwrap_or(false)
}

fn existing_cli_ini(php: &Path) -> io::Result<bool> {
    for name in ["php-cli.ini", "php.ini"] {
        match fs::symlink_metadata(php.join(name)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

pub fn create_cli_ini(php: &Path) -> io::Result<()> {
    if existing_cli_ini(php)? {
        return Ok(());
    }
    let path = php.join("php.ini");
    let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Err(error) = file.write_all(cli_defaults(php).as_bytes()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_only_load_bundled_extensions_and_preserve_existing_ini_files() {
        let php = tempfile::tempdir().unwrap();
        let root = php.path();
        fs::create_dir(root.join("ext")).unwrap();
        for name in [
            "php_mbstring.dll",
            "php_pdo_sqlite.dll",
            "php_unrelated.dll",
        ] {
            fs::write(root.join("ext").join(name), "fixture").unwrap();
        }
        let cli_ini = root.join("php-cli.ini");
        fs::write(&cli_ini, "custom CLI settings").unwrap();
        assert!(has_cli_ini(root));
        create_cli_ini(root).unwrap();
        assert!(!root.join("php.ini").exists());
        assert_eq!(fs::read_to_string(&cli_ini).unwrap(), "custom CLI settings");
        fs::remove_file(cli_ini).unwrap();
        assert!(!has_cli_ini(root));
        create_cli_ini(root).unwrap();
        let ini = root.join("php.ini");
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            "extension_dir=PHP_BINARY \"/../ext\"\nextension=mbstring\nextension=pdo_sqlite\n"
        );
        fs::write(&ini, "custom settings").unwrap();
        create_cli_ini(root).unwrap();
        assert_eq!(fs::read_to_string(&ini).unwrap(), "custom settings");
    }
}
