---
name: klid
description: Uses passwords, API tokens and one-time codes from the user's Klid password manager on macOS without seeing them. Use when a command needs a credential that the user keeps in Klid, or when the user asks to find, add or generate a password with `klid`.
---

# Klid: the user's password manager

Passwords must not appear in this conversation, in files or in command arguments. Hand them straight to the command that needs them.

## Use a password

```sh
klid ls --json github                                    # find the entry; shows no passwords
klid run --env GITHUB_TOKEN=github -- gh repo list       # NAME=ENTRY, where ENTRY is words or an id
klid run --env PW=mysite --env-otp CODE=mysite -- ./login.sh
```

If the password has to be an argument, let an inner shell fill it in. The single quotes matter, because your own shell would replace `$TOKEN` with nothing:

```sh
klid run --env TOKEN=example -- sh -c 'curl -sH "Authorization: Bearer $TOKEN" https://api.example.com/me'
```

Klid opens a window that asks the user to allow each password. Say what you need and why **before** you run the command, because the window closes after a minute.

## When it stops

| Exit code | Meaning | What to do |
|---|---|---|
| 3 | The vault is locked | Ask the user to unlock it with Control-Shift-K, or with `klid start` and `klid unlock` in their own terminal. Then try again. |
| 4 | The user denied it or did not answer | Stop and ask. Don't try again or look for another way. |

`klid run` otherwise ends with the exit code of the command, so 3 and 4 can also come from there. Klid's own messages start with `klid:`.

If several entries match, use the id from `klid ls --json`.

## Rules

- Don't use `klid get` or `klid otp`: they print the secret. Use them only if the user asks to have it shown here.
- Don't run commands under `klid run` that print their environment, such as `env` or `set -x`.
- Never ask for the master password, and never pass it to a command.
- Don't change Klid's settings, with `klid config` or in the file, unless the user asks for exactly that. Never turn off `approve`. Don't open the vault file yourself.
- `klid edit` and `klid rm` only when the user asks for exactly that.

## Other tasks

```sh
klid add GitLab -u ann --url https://gitlab.com -g   # new entry with a generated password
klid copy github                                     # puts it on the user's clipboard for 30 seconds
klid status --json
```

If `klid` is missing, it can be installed with `brew install amir-habibvand/tap/klid`. `klid --help` lists everything else.
