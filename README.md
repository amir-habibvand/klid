# Klid

A keyboard-first password manager for macOS 14 and later, written in Rust. *Klid* is short for *kelid*, Persian for "key".

Press <kbd>⌃⇧K</kbd>, type a few letters, press <kbd>↩</kbd>, and paste with <kbd>⌘V</kbd>. Everything can be done in the window or on the command line.

**Klid is new and nobody has audited it.** Keep a second copy of your passwords somewhere else.

<picture>
  <source srcset="site/dark.png" media="(prefers-color-scheme: dark)">
  <img src="site/light.png" width="620" alt="The Klid window: a search field above a list of entries">
</picture>

## Install

```sh
brew install amir-habibvand/tap/klid
klid init
klid start
```

`klid init` creates the vault and asks you to choose its master password. You can also do that in the window. Nobody can recover it if you forget it.

Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later. On other Macs, it builds Klid from source. That takes a few minutes, and much longer on Intel Macs. You can also [build it yourself](#build-it-yourself).

### Build it yourself

With Homebrew, which also installs what is needed to compile it:

```sh
brew install --build-from-source amir-habibvand/tap/klid
```

Without Homebrew, you need [Rust](https://rustup.rs) and Apple's command line tools (`xcode-select --install`):

```sh
git clone https://github.com/amir-habibvand/klid.git
cd klid
scripts/bundle.sh
```

Then move `dist/Klid.app` to Applications. For the `klid` command, link to the program inside the app from a folder in your `PATH`:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/Klid.app/Contents/MacOS/Klid /usr/local/bin/klid
```

## Command line

```sh
klid add GitHub -u ann --url https://github.com   # asks for the password
klid add GitLab -u ann -g                         # generates one
klid ls git
klid copy github          # cleared from the clipboard after 30 seconds
klid copy github --user
klid copy github --otp
klid get github           # prints it, for scripts
klid run --env GITHUB_TOKEN=github -- gh repo list   # hands it to a command without printing it
klid edit github --password
klid edit github --otp    # asks for the secret or otpauth:// link
klid rm github            # moves it to the recycle bin
klid generate 32
klid passwd               # changes the master password
klid config set clear_after 60
klid --help
```

Any words from the title, user name, URL or group find an entry, and so does its id from `klid ls --json`. If several match, Klid lists them instead of guessing.

While the app runs, it keeps the vault unlocked, so commands don't ask for the master password each time. Without the app, every command asks. When the input is not a terminal, secrets are read from it, one per line, with the master password first.

## Scripts and AI agents

Claude Code, Codex, Cursor and other agents that can run commands can use passwords from Klid without seeing them, and only when you allow it.

- While the app holds the vault unlocked, it opens a window before a program reads a password or one-time code, or changes or deletes an entry. The window shows the entry, the command and what started it. <kbd>⌘Y</kbd> allows it once, <kbd>↩</kbd> denies it, and no answer within a minute counts as no. Your own `klid get` and `klid copy` ask too, because Klid cannot tell who typed them.
- `klid run` puts passwords (`--env`) and one-time codes (`--env-otp`) into the environment of one command, so they stay out of the output. The command itself can still print them, so read it before you allow it.
- Changing a setting on the command line asks too.
- `klid ls`, `klid show` and `klid status` accept `--json`. Lists include notes, so don't keep secrets there.
- The exit code is 3 if the vault is locked and 4 if you denied the request.

The [skill](skills/klid/SKILL.md) teaches agents to use `klid run`, and to stop when you say no. It uses the open [Agent Skills](https://agentskills.io) format:

```sh
klid skill install
```

This installs it for Claude Code, Codex, Cursor, Gemini CLI and GitHub Copilot, whichever you use. There is also a button under **Settings → Programs & AI**. For another agent, add `--to` and its skills folder. The skill is a link into the app, so upgrades update it too. `--copy` gives you a copy to change instead. Before you uninstall Klid, run `klid skill remove`. The skill only guides agents. The window is what stops them.

## Keys

| Key | Action |
|---|---|
| <kbd>⌃⇧K</kbd> | Open or close the search window |
| <kbd>↩</kbd> or <kbd>⌘1</kbd>–<kbd>⌘9</kbd> | Copy the password |
| <kbd>⌘U</kbd> / <kbd>⌘T</kbd> | Copy the user name / one-time code |
| <kbd>⌘O</kbd> | Open the site |
| <kbd>⌘N</kbd> / <kbd>⌘E</kbd> / <kbd>⌘⌫</kbd> | Add / edit / delete an entry |
| <kbd>⌘L</kbd> | Lock |
| <kbd>⌘,</kbd> | Settings |

## Settings

Press <kbd>⌘,</kbd> in the search window, choose **Settings…** in the menu bar, or run `klid settings`: the hotkey, the vault's location, the times until the clipboard is cleared and the vault locks, and whether programs need your approval. Changes there apply immediately. To use an existing KeePass file, choose it under **Vault**.

`klid config` prints the settings, and `klid config set` changes one of them. The running app asks you first, and then uses it immediately. The settings are in a commented text file, which `klid config edit` opens. Restart Klid after changing the file. That locks the vault, so a program cannot quietly turn off the approvals. If the file has a mistake, Klid uses the default settings, with approvals on, and says what is wrong.

## Security

- The vault is a KeePass file (KDBX 4), so KeePassXC and other apps can open it. New vaults use Argon2id with 128 MiB and AES-256.
- Every save is read back and compared before it replaces the vault, and the previous version stays next to it as `.bak`.
- The vault locks after 10 minutes without use, when the screen locks, and when the Mac sleeps.
- Copies are marked confidential, so clipboard managers such as [Pst](https://github.com/amir-habibvand/pst) skip them, and stay off your other devices.
- **While the vault is unlocked, any program running as you can ask for passwords**, and you decide in a window. This stops careless programs, not determined malware: a program can disguise its name, change Klid's settings file, or click for you if macOS allows it to control your Mac. Lock the vault when you don't need it.
- Secrets are wiped from memory where possible, but not everywhere.
- Klid makes no network connections.
- Found a security problem? See [SECURITY.md](SECURITY.md).

Not supported yet: key files, hardware keys, Touch ID, autofill and importing.

## Development

```sh
cargo test
KLID_DIR=/tmp/klid KLID_PASTEBOARD=test cargo run -- app   # separate vault and clipboard
```

The website is the `site` folder, plain HTML without a build step. Cloudflare publishes it to <https://klid.amirhabibvand.dev> from the `release` branch, which moves with each release.

To release a new version, write what changed below "Unreleased" in [CHANGELOG.md](CHANGELOG.md), push it, and start the **Release** workflow on GitHub or with `gh workflow run release.yml -f bump=patch`. Add `-f dry_run=true` to try it first. If it stops halfway, choose **Re-run failed jobs**.

## Support

Klid is free, and stays free. If you'd like to support my open-source work, you can [sponsor me on GitHub](https://github.com/sponsors/amir-habibvand).

## License

Copyright © 2026 amir-habibvand. Klid is free software under the [GNU General Public License, version 3](LICENSE). It comes with no warranty.
