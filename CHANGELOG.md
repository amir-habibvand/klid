# Changelog

Write what changed below "Unreleased". The release workflow turns it into the notes of the next release.

## Unreleased

## 0.3.1 (2026-12-31)

- Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later, so you no longer wait for it to compile.
- **Security:** a copied password is also cleared from the clipboard if Klid was upgraded and not restarted yet. It stayed there before.
- Copies are marked confidential in the same step, so a clipboard manager can no longer catch one before the mark is there.
- With a mistake in the settings file, Klid starts with the default settings and says what is wrong. It did not start before.

## 0.3.0 (2026-12-31)

Klid no longer needs the terminal for everyday use.

- **Entries in the window:** <kbd>⌘N</kbd> adds one, <kbd>⌘E</kbd> edits it, and <kbd>⌘⌫</kbd> moves it to the recycle bin. If there is no vault yet, the window creates it.
- **Settings window:** press <kbd>⌘,</kbd> or run `klid settings`. Change the hotkey, the vault, the times, the approvals and the master password, and install the skill for AI agents.
- **`klid config`** has `get`, `set`, `edit`, `path` and `reset`. The running app asks you before it accepts a change from the command line, so a program cannot turn off the approvals by itself.
- After a dialog, you are back in the app you used before.
- `klid quit` works like `klid stop`, `klid delete` like `klid rm`, and `klid login status` is new.

**Changed:** `klid config` now prints the settings. Use `klid config path` for the path of the file.

## 0.2.1 (2026-12-31)

`klid skill install` teaches AI agents to use passwords without seeing them. It works for Claude Code, Codex, Cursor, Gemini CLI and GitHub Copilot, and needs no Node.js. The skill is a link into the app, so later upgrades update it too. `klid skill remove` takes it away again, which you should do before you uninstall.

`klid skill` prints the guide, and `klid --help` has a short version for agents that don't have it.

If you come from 0.1.0, also restart Klid with `klid stop; klid start`. Until then, the old version keeps running and does not ask before programs read passwords.

## 0.2.0 (2026-12-31)

Klid now asks you before another program gets a password.

- **Approvals:** while the vault is unlocked, a window asks before a program reads a password or one-time code, or changes or deletes an entry. It shows the command and what started it. No answer within a minute counts as no.
- **`klid run`** hands passwords to a command without printing them: `klid run --env GITHUB_TOKEN=github -- gh repo list`
- `klid show` and `klid status` accept `--json`, and every command accepts an entry's id.
- The exit code is 3 if the vault is locked and 4 if you denied the request.
- A skill teaches AI agents such as Claude Code, Codex and Cursor to use all this: `npx skills add amir-habibvand/klid -g`

Your own `klid get` and `klid copy` ask too, because Klid cannot tell who typed them. To turn approvals off, set `approve = false` in the file that `klid config` prints, and restart Klid.

**Restart Klid after upgrading.** Until then, the old version keeps running and does not ask.

## 0.1.0 (2026-12-30)

The first release of Klid, a keyboard-first password manager for macOS 14 and later.

```sh
brew install amir-habibvand/tap/klid
klid init
klid start
```

Press Control-Shift-K, type a few letters, copy the password with Return, and paste it with Command-V. The vault is a KeePass file that other apps can open.

This is an early version that nobody has audited, so keep a second copy of your passwords somewhere else. Please report problems under Issues.
