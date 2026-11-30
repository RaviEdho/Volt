# Volt

A Windows desktop app for local development. Serve multiple projects with a shared Apache, PHP, and MySQL stack. Volt can download standalone runtimes, import ZIP files or extracted folders, or use binaries already on disk.

## Run locally

Install Node.js, Rust using the MSVC toolchain, and the [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows).

```sh
npm ci
npm run tauri dev
```

## Windows installer and storage

Build the installer with `npm run tauri build`. The setup executable is generated under `src-tauri/target/release/bundle/nsis/`. Fresh installs default to `C:\Volt` for the current Windows user. If that folder isn’t writable, choose a folder your account can write to; setup does not elevate itself. On a shared computer, choose a private folder under your Windows profile if other local users shouldn’t be able to read your project data.

```text
C:\Volt\
  volt.exe
  runtimes\php\8.4.28\
  runtimes\apache\2.4.71\
  runtimes\mysql\8.4.13\
  runtimes\composer\2.11.3\
  data\mysql-versions\8.4.13\
  config\
```

Runtimes, databases, and settings live next to `volt.exe` even when you choose a different install folder. Updates leave those folders in place. Data from the earlier AppData-based preview stays untouched. `npm run tauri dev` uses the project's ignored `.volt-dev` folder instead. Windows user PATH entries and `.test` hosts mappings are still stored by Windows.

When you uninstall, a **Delete Volt data** checkbox (checked by default) removes the `runtimes`, `data`, and `config` folders — including MySQL databases — plus Volt-managed user PATH entries and Volt-managed `.test` hosts entries (which need a UAC prompt), and any leftover AppData copy from the earlier preview. Uncheck it to keep runtimes and databases for a reinstall. Volt does not delete project folders, which are referenced — never copied — by the project list.

Maintainers: see the [release guide](docs/RELEASING.md) for versioning and GitHub releases.

## Set up the environment

Open **Environment** in Volt and expand **Install / import** for PHP, Apache, or MySQL. Select a version and click **Download ZIP**, click **Import ZIP…** to select an x64 distribution you already downloaded, or click **Import folder…** to select the extracted folder containing the runtime files. Volt unpacks ZIPs automatically and runs the imported binary to detect its version, so only import distributions you trust. MySQL imports don’t install the existing `data` folder or `my.ini`/`my.cnf` files. The version dropdown shows each ZIP’s download size. **Environment** shows how much has downloaded and lets you cancel an active transfer. Canceling discards the partial download without installing it. Volt verifies built-in downloads against pinned SHA-256 checksums before installing. Volt won’t overwrite a nonempty version folder. Older releases are provided for local compatibility testing.

To install manually, click **Open runtimes**, extract into any subfolder under `runtimes\<component>\` (the name doesn't have to match the version), then click **Rescan** — Volt runs the binary and shows its detected version:

| Runtime folder under `C:\Volt\runtimes` (default) | Expected layout |
| --- | --- |
| `php\<any-name>` | `php.exe`, `php7ts.dll`/`php7apache2_4.dll` (PHP 7 TS) or `php8ts.dll`/`php8apache2_4.dll` (PHP 8 TS), and `ext\php_pdo_mysql.dll` |
| `apache\<any-name>` | `bin\httpd.exe`, `conf\mime.types`, and `modules` (Apache 2.4) |
| `mysql\<any-name>` | `bin\mysqld.exe` and `bin\mysql.exe` (MySQL 5.7/8.0/8.4, MariaDB 10.x) |
| `composer\<any-name>` | `composer.phar` |

Install the [Microsoft Visual C++ x64 Redistributable](https://aka.ms/vc14/vc_redist.x64.exe) if required by your binaries. The ZIP installer validates downloaded and imported executables before putting them in place. Rescan checks the folder layout of files you add manually. Service toggles use the chosen active versions. To reuse a distribution from Laragon, use **Import folder…**. Stop Apache before changing PHP or Apache versions, and stop MySQL before changing its version. Existing flat runtime folders appear as **Existing install (unversioned)** and remain in place.

Turn on **User PATH** next to **Open runtimes** to expose `php`, `composer`, `httpd`, `mysql`, and the other bundled CLI tools. Volt switches its PATH entries to match the active versions without changing unrelated entries or the system PATH. Turning it off removes only entries Volt added. Reopen your terminal (and its parent app if needed), then try `where.exe php`, `where.exe httpd`, and `where.exe mysql`. Earlier PATH entries can still take precedence. Use Volt to start the services; commands run directly in your terminal do not use Volt’s generated service configuration.

### Use Composer with PHP

Open **Environment → Composer → Install / import** to download a pinned, SHA-256-verified release or import a `composer.phar` for another stable Composer 2 release. Importing requires an active PHP version because Volt runs the PHAR to check its version. Only import a PHAR you trust. Use **Active version** on the Composer card to switch between installed versions without stopping a service. Use Volt instead of `composer self-update` to keep the version label in sync with the installed PHAR. PHP downloads and imports no longer install Composer.

With **User PATH** enabled, open a new terminal and run `composer --version`. Without PATH management, run the **Launcher** path shown on the Composer card (normally `C:\Volt\runtimes\composer\bin\composer.bat`). Run Composer commands from your project folder. The launcher uses Volt’s active `php.exe` and honors an existing `php-cli.ini` or `php.ini`; enable OpenSSL in custom PHP configurations so Composer can download over HTTPS. Volt doesn’t run `composer install` for your projects.

If the active PHP already has a Volt-bundled `volt-composer` folder, Volt leaves it in place and uses it until a standalone Composer version is selected.

## Run the PHP demo

Select an installed Apache 2.4 and Thread Safe PHP 7 or 8 version in **Environment**, then turn on **Apache + PHP**. PHP runs inside Apache and has no separate switch. Once ready, click **Open demo** to view the PHP version at `http://127.0.0.1:8080/`. Turn off Apache to take the demo offline. Closing Volt normally also stops its Apache process. If another app is already using port 8080, free the port before starting Volt.

Volt generates a temporary Apache config, binds only to loopback, and does not change your existing Apache or PHP setup or register a Windows service. Startup errors and available Apache logs appear in the app.

## Serve existing projects

1. With Apache stopped, add a project in Volt. Enter its full folder path and a relative web root. Use `public` for projects that have one, or `.` only if the **entire** folder is meant to be served.
2. Click **Sync .test domains** and approve the Windows UAC prompt. Volt maps registered names to `127.0.0.1` in the Windows hosts file. It leaves unrelated entries alone and refuses to overwrite a name already mapped to another address.
3. Turn on **Apache + PHP**, then click **Open** next to a project. For example, `blog` opens at `http://blog.test:8080`. All projects run together on the same Apache and PHP instance.
4. To remove a project, stop Apache, remove it from the list, then sync again to remove its Volt-managed hosts entry. Removing a project does not delete any of its files. Hosts entries persist across app restarts.

Volt serves PHP and static files and routes missing paths to a web root’s `index.php` when present. It doesn’t read `.htaccess`, install project dependencies, or set up project databases automatically. Only register code you trust: it runs with your Windows user permissions.

### Run Laravel locally

With a current PHP 8.3+ build, Volt enables the bundled Laravel extensions for Apache, including the MySQL and SQLite PDO drivers. New PHP downloads and imports also get these defaults for command-line PHP if no `php.ini` or `php-cli.ini` exists. For an older or manually installed PHP build, select it and use **Environment → PHP → Install / import → Set up PHP CLI**. Volt leaves existing CLI config files alone. If you use a custom file, use `php --ini` to find it and enable the required extensions there (`curl`, `fileinfo`, `mbstring`, `openssl`, and the PDO driver for your database; `zip` is useful for Composer).

1. Enable **User PATH** and open a new terminal. For a fresh Laravel 13 app, run `composer create-project laravel/laravel my-app "^13.0"`. For an existing app, run `composer install` and follow its `.env` and database setup instructions.
2. With Apache stopped, add the app’s folder to Volt with web root `public`. Sync `.test` domains, start **Apache + PHP**, and open the project. For a slug of `my-app`, use `APP_URL=http://my-app.test:8080` in `.env`.
3. A fresh Laravel app can use SQLite without starting MySQL. To use Volt’s MySQL instead, configure `DB_CONNECTION=mysql`, `DB_HOST=127.0.0.1`, `DB_PORT=3307`, and a database and account you created for the app. Run `php artisan migrate` if the app needs it. If the project uses Vite, install its frontend dependencies and run its build or dev script separately.

## Run MySQL

1. Select an installed MySQL (5.7, 8.0, 8.4) or MariaDB 10.x version and turn on **MySQL server**. The server listens only at `127.0.0.1:3307`. Each exact version has its own data directory under `C:\Volt\data\mysql-versions\<version>`. The existing unversioned MySQL install still uses `C:\Volt\data\mysql`. A different data directory starts with its own databases and accounts; switching back restores the previous version’s data. Volt doesn’t move or upgrade databases between versions, or use Laragon’s data or option files.
2. On the first start of a data directory, expand **Saved root password**. Volt saves the generated temporary root password beside that data directory, so it stays available to copy whenever you need it. Keep it private. MySQL requires it to be changed before the first administrative session can run other statements.
3. In PowerShell, run the bundled MySQL client (replace the folder path). Enter the temporary password at the prompt, not as a command-line argument:

   ```powershell
   & 'C:\path\to\mysql-8.4\bin\mysql.exe' --no-defaults --no-login-paths --protocol=TCP --host=127.0.0.1 --port=3307 --user=root --password --ssl-mode=REQUIRED --connect-expired-password
   ```

   ```sql
   ALTER USER USER() IDENTIFIED BY 'REPLACE_WITH_A_STRONG_ROOT_PASSWORD';
   ```

If you change the temporary password, the copy saved by Volt is only a record of the generated temporary password and no longer works. If you need a fresh temporary password, expand **Saved root password**, choose **Reset password**, and confirm. Volt stops MySQL, generates a new temporary root password, starts MySQL again, and saves the new password beside the data directory. Your databases and accounts are not deleted. If you delete Volt’s saved password file, the panel shows a warning; it does not reset the password automatically. For a manual reset, see [MySQL’s root password reset instructions](https://dev.mysql.com/doc/refman/8.4/en/resetting-permissions.html) and use the Volt data directory shown in the app.

Use a separate, database-scoped account for each project, not `root`. Use `127.0.0.1` as the application's database host and `3307` as the port. Turning off **MySQL server** or closing Volt normally stops its MySQL process without deleting data.

### Try the PHP counter

Run these statements in the root MySQL session. Choose a different strong password for the demo account. In `GRANT`, the qualified table name gives the app access to just this table.

```sql
CREATE DATABASE volt_counter;
CREATE TABLE volt_counter.counter (id TINYINT PRIMARY KEY, hits BIGINT NOT NULL);
INSERT INTO volt_counter.counter (id, hits) VALUES (1, 0);
CREATE USER 'volt_counter'@'127.0.0.1' IDENTIFIED BY 'REPLACE_WITH_A_STRONG_DEMO_PASSWORD';
GRANT SELECT, UPDATE ON volt_counter.counter TO 'volt_counter'@'127.0.0.1';
```

Copy `examples/mysql-counter/db.local.example.php` to `examples/mysql-counter/db.local.php` and set the demo password there. Register the `examples/mysql-counter` folder as `mysql-counter` in Volt with web root `public`, sync the domain, then start Apache and open the project. Click **Increment**, stop and restart MySQL, and reload the page. The saved count should stay the same. Keep `db.local.php` outside `public`, and don’t commit it.

For a browser-only UI preview, use `npm run dev`. To type-check and build the frontend, run `npm run build`.

To smoke-test a fresh Laravel 13 app with SQLite, free loopback port 8080 and run `cargo test --locked --manifest-path src-tauri/Cargo.toml serves_fresh_laravel_with_sqlite -- --ignored`. It downloads the pinned runtimes and Laravel dependencies into a temporary folder and doesn’t change your hosts file or PATH. Set `VOLT_TEST_COMPOSER_CACHE` to a test cache folder to reuse Composer downloads across runs.

To test the actual pinned downloads, run `cargo test --manifest-path src-tauri/Cargo.toml downloads_and_validates_pinned_stack -- --ignored`. To test installing, importing, and switching Composer with PHP, run `cargo test --manifest-path src-tauri/Cargo.toml installs_imports_and_switches_composer -- --ignored`. These tests use temporary folders and don’t change your PATH.

To run the PHP/MySQL smoke test, set `VOLT_TEST_MYSQL`, `VOLT_TEST_APACHE`, and `VOLT_TEST_PHP` to the respective binary folders, free ports 3307 and 8080, then run `cargo test --manifest-path src-tauri/Cargo.toml php_counter_survives_mysql_restart -- --ignored`. The test creates and removes its own data directory.
