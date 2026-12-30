# Making a release

1. Set `version` in `Cargo.toml`.
2. `cargo xtask check` has to pass, and so do `cargo xtask bench` and `cargo xtask measure` on a quiet computer.
3. `cargo test -p app -- --ignored fifty_tabs --nocapture` (about 2 minutes; makes and removes its own LocalDB instance). `cargo test -p meta --test server -- --ignored a_user_without_a_login` does the same for a user without a login, in some seconds. The variables `TEST_SQL_SERVER`, `TEST_SQL_USER` and `TEST_SQL_PASSWORD` let the tests use another server; for the older versions, `sqllocaldb create SqlStudio2016 13.0` and the like make an instance if that LocalDB is installed, and `(localdb)\SqlStudio2016` is its name; `TEST_SQL_OTHER` names a second one, which `a_database_moves_to_another_version` and `different_servers_answer_together` need; on one that others use, only run those that stay in databases of their own. `a_job_really_runs` and `a_compressed_backup_is_smaller_and_comes_back` need a full SQL Server with a running Agent, and clean up after themselves.
4. `cargo xtask package` writes the installer to `target/installer`. It says so if the installer is over 20 MB. The first build takes about 15 minutes. GitHub builds it as well, after each push to `main` (`.github/workflows/build.yml`): the run has the files `installer`, with checksums, and `symbols` for two weeks. It publishes nothing. What is published should come from there, because then everybody can see what it was made of.
5. Keep `target/symbols/<version>.exe` of the same build. Without it, crash reports of that version cannot be read: `cargo xtask where app+0x1234 app+0x5678`.
6. Install it on a clean Windows and go through the list below.
7. Write `docs/releases/<version>.md`. Take the installer from the run on GitHub that built this very commit, and compare it with `SHA256SUMS.txt`.
8. Publish: a release `v<version>` with these notes, a link to the run, and every file of `installer`. Not as a preview, because then nobody's "Check for updates" finds it. In the README, the status and [CODE_SIGNING.md](CODE_SIGNING.md) have to be true again.

## Decisions that are still open

| What | Where it goes |
|---|---|
| Name | `APP_NAME` in `crates/app/src/main.rs`; window, menus, installer and program file follow |
| App ID | `APP_ID` in `crates/profiles/src/lib.rs`; data folder and stored passwords follow, and the installer with `App` behind it. After the first release it cannot be changed without moving people's data |
| Icon | `assets/app.ico`, for the program and the installer. `node assets/icon/make.js` draws it from the two SVG files beside it |
| Certificate | `APP_SIGN`: the parameters for `signtool.exe`. The plan is [SignPath Foundation](https://signpath.org/terms), free for open source: it wants a version that is published already, a build like the one above, two-factor sign-in for all, and a page about how releases are signed. No certificate takes the warning of Windows away at once, not even an expensive one |
| Where new versions are published | **Decided** on 2026-12-30: the newest release on GitHub. Its files have to be all of `target/installer`. `APP_UPDATES` names another https address when the program is built. A release marked as a preview is not found by "Check for updates" |

## By hand, on a clean Windows

First the [checklist](CHECKLIST.md) for dialogs, keyboard, mouse and Excel, about 15 minutes. Then:

- Installs without administrator rights, starts, connects, and is gone after uninstalling. Saved connections and the history are still there after installing, installing again and uninstalling: they are in `%LocalAppData%\MsSqlDevClient`, the program in `%LocalAppData%\MsSqlDevClientApp`.
- Narrator: read the connection screen, the tree, a result grid and a plan.
- Everything can be done without a mouse.
- A contrast theme of Windows is followed.
- A second monitor with another scaling, and Remote Desktop.
- Sleep for some minutes with a tab connected, then run a query.
- A new version is found, downloaded and used after a restart.
