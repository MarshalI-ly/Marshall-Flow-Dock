# Marshall Flow

A glass dock for Windows 11 that replaces the taskbar. Rust + Direct3D 11, no web tech, low RAM.

- Pinned apps on the left, open apps on the right (click-hold and drag to reorder)
- M search bar, now playing with controls, clock, wifi/sound, notifications, show-desktop
- Hides the normal Windows taskbar, auto-hides itself
- Updates itself from this repo's GitHub Releases

## Install (on your PC)
1. Install Rust + Visual Studio Build Tools (once).
2. Double-click **install.bat**. It builds the app, installs it to `%LOCALAPPDATA%\Programs\MarshallFlow`, adds Desktop/Start shortcuts and starts it.
3. Right-click the dock -> tick **Start with Windows** if you want.

## The M search bar
- Click the **M** -> Windows search.
- Click the **search text** and type:
  - `/checkupd` -> checks GitHub. A popup says *up to date*, or *Restart and update / Cancel* if there is a newer release.
  - anything else + Enter -> opens Windows search with your text typed in.
  - Esc cancels.

## Put it on GitHub (one time)
1. On github.com create a new **public** repository named `MarshallFlow` (empty, no README). Public matters: the app checks for updates without logging in.
2. Install git: `winget install Git.Git` (then reopen the terminal).
3. In the project folder:
```
git init
git add .
git commit -m "Marshall Flow v0.4.0"
git branch -M main
git remote add origin https://github.com/YOUR-USERNAME/MarshallFlow.git
git push -u origin main
git tag v0.4.0
git push origin v0.4.0
```
4. Wait about 3 minutes. GitHub builds the exe (repo -> Actions tab) and creates a **Release** with `MarshallFlow.exe` on it.
5. If your repo is not `MarshalI-ly/MarshallFlow`, put the right one in `%APPDATA%\MarshallFlow\config.txt` as a line `repo=YOUR-USERNAME/MarshallFlow` (or change `DEFAULT_REPO` at the top of `src/main.rs`).

## Publishing an update
1. Change the code, test it with `cargo run`.
2. Pick the next version number and run:
```
git add .
git commit -m "what changed"
git push
git tag v0.4.1
git push origin v0.4.1
```
3. Wait for the Action to finish (green check). Now on any PC with the app, type `/checkupd` in the M search bar -> **Restart and update**.

The version number comes from the tag, so just always use a bigger one than the last (v0.4.1, v0.4.2, v0.5.0 ...).

## If something goes wrong
- Taskbar missing after a crash: run **restore-taskbar.bat** (or restart explorer.exe in Task Manager).
- Crash details: `%APPDATA%\MarshallFlow\crash.txt` and `log.txt`.
- `/checkupd` says "Can't update this copy": you are running the `cargo run` build. Use the installed app (install.bat).
- Settings: `%APPDATA%\MarshallFlow\config.txt`, pinned apps: `pinned.txt`.

## Dev flags
`--show-taskbar` (don't hide the Windows taskbar this run), `--restore` (bring it back and exit).
