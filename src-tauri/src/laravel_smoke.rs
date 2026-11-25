use super::*;
use crate::runtime::{self, Downloads, LAUNCHER, Runtime, load_selection, sync_composer_launcher};

fn request(path: &str) -> String {
    let mut stream = TcpStream::connect(ADDRESS).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: laravel-smoke.test:{PORT}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?}\n{stdout}\n{stderr}");
    stdout.into_owned()
}

#[test]
#[ignore = "downloads vendor runtimes and Laravel 13 dependencies; needs the VC++ x64 runtime and port 8080"]
fn serves_fresh_laravel_with_sqlite() {
    let sandbox = tempfile::Builder::new()
        .prefix("Volt's Laravel test ")
        .tempdir()
        .unwrap();
    let runtimes = sandbox.path().join("runtimes");
    let downloads = Downloads::default();
    let install = |id: Runtime| {
        let version = runtime::install(
            &runtimes,
            id,
            Some(id.packages()[0].version.into()),
            None,
            &downloads,
            |_| {},
        )
        .unwrap();
        id.installed_folder(&runtimes, &version).unwrap()
    };
    let php = install(Runtime::Php);
    let apache_dir = install(Runtime::Apache);
    install(Runtime::Composer);
    let project = sandbox.path().join("laravel-project");
    let ini_scan = sandbox.path().join("empty-ini-scan");
    fs::create_dir(&ini_scan).unwrap();
    let ini = php.join("php.ini");
    let php_command = |dir: &Path| {
        let mut command = Command::new(php.join("php.exe"));
        command
            .current_dir(dir)
            .env("PHPRC", &ini)
            .env("PHP_INI_SCAN_DIR", &ini_scan);
        command
    };
    let modules = run(php_command(sandbox.path()).arg("-m"));
    for module in [
        "ctype",
        "curl",
        "dom",
        "fileinfo",
        "filter",
        "hash",
        "mbstring",
        "openssl",
        "pcre",
        "PDO",
        "pdo_mysql",
        "pdo_sqlite",
        "session",
        "sqlite3",
        "tokenizer",
        "xml",
        "zip",
    ] {
        assert!(
            modules.lines().any(|line| line == module),
            "Missing PHP module {module}:\n{modules}"
        );
    }
    let selection = load_selection(&runtimes).unwrap();
    let composer = sync_composer_launcher(&runtimes, &selection)
        .unwrap()
        .unwrap();
    let cache = env::var_os("VOLT_TEST_COMPOSER_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| sandbox.path().join("composer-cache"));
    let created = Command::new(composer.join(LAUNCHER))
        .current_dir(sandbox.path())
        .env("PHPRC", &ini)
        .env("PHP_INI_SCAN_DIR", &ini_scan)
        .env("COMPOSER_HOME", sandbox.path().join("composer-home"))
        .env("COMPOSER_CACHE_DIR", cache)
        .env("COMPOSER_PROCESS_TIMEOUT", "120")
        .args([
            "create-project",
            "--no-interaction",
            "--no-ansi",
            "--prefer-dist",
            "--no-progress",
            "--no-dev",
            "laravel/laravel",
            "laravel-project",
            "^13.0",
        ])
        .status()
        .unwrap();
    assert!(created.success(), "Composer exited with {created}");
    let artisan = run(php_command(&project).args(["artisan", "--version", "--no-ansi"]));
    assert!(artisan.contains("Laravel Framework 13."), "{artisan:?}");
    assert!(project.join("database/database.sqlite").is_file());
    fs::OpenOptions::new().append(true).open(project.join("routes/web.php")).unwrap().write_all(
        b"\nRoute::get('/volt/nested', function () {\n    $count = \\Illuminate\\Support\\Facades\\DB::table('migrations')->count();\n    if ($count < 1) abort(500);\n    return 'Volt Laravel SQLite OK';\n});\n"
    ).unwrap();
    fs::write(project.join("private-check.txt"), "volt-private-fixture").unwrap();
    fs::write(
        project.join("public/.private-check"),
        "volt-private-fixture",
    )
    .unwrap();
    fs::write(
        project.join("public/static-check.txt"),
        "volt-static-fixture",
    )
    .unwrap();

    let mut apache = Apache::default();
    let status = apache.start(
        &apache_dir.display().to_string(),
        &php.display().to_string(),
        &[Project {
            slug: "laravel-smoke".into(),
            folder: project.display().to_string(),
            web_root: "public".into(),
        }],
    );
    assert!(status.ready, "{:?}\n{}", status.error, status.logs);
    assert!(!status.logs.contains("PHP Startup:"), "{}", status.logs);
    let root = request("/");
    assert!(
        root.lines().next().unwrap().split_ascii_whitespace().nth(1) == Some("200")
            && root.contains("Laravel"),
        "{}: {}",
        root.lines().next().unwrap(),
        apache.status().logs
    );
    let routed = request("/volt/nested");
    assert!(
        routed.starts_with("HTTP/")
            && routed
                .split("\r\n\r\n")
                .nth(1)
                .is_some_and(|body| body.trim() == "Volt Laravel SQLite OK"),
        "{}: {}",
        routed.lines().next().unwrap(),
        apache.status().logs
    );
    let asset = request("/static-check.txt");
    assert!(asset.contains("volt-static-fixture"), "{asset}");
    for path in ["/.env", "/private-check.txt", "/.private-check"] {
        let response = request(path);
        assert!(!response.lines().next().unwrap().contains(" 200 "));
        assert!(!response.contains("volt-private-fixture") && !response.contains("APP_KEY="));
    }
    apache.stop();
}
