# Remote Files — an Ardoise Editor plugin

The files of other machines, over SSH, in [Ardoise Editor](https://github.com/ardoise-editor/ardoise). The system's `ssh` does the work: keys, the agent and `~/.ssh/config` apply. Pick a file in the panel: a copy is kept here and opened like any file, and sent back at each save.

## Machines

Type `user@host` in the panel, with a folder or a file if you like: `user@host:/path/file`, `host:2222`, `host:~/folder` and `ssh://user@[::1]:2222/path` work. Those of `~/.ssh/config` are listed. **+** writes a machine down with its name, port, user, private key, bastion and first folder. Folders can be favorites.

## Files

Filter a folder, search below it by name or in the text, sort it, and create, rename, delete, send, download or copy the path of what it holds. A terminal opens in the folder shown.

A file is written once all its bytes are there: it keeps its rights and its links. If it changed on the machine since, nothing is overwritten: merge the two versions, send yours or take the server's. The copy kept here is deleted when the file is closed, unless the settings say otherwise.

The machine needs a POSIX `sh`, whatever the shell of the user is. Without one, SFTP is used: all works but the terminal and the search in the text. FTP is not supported: it sends passwords and files in clear.

## Passwords

`ssh` asks, the plugin shows the question in a hidden field and hands over the answer. A password or a passphrase is kept only if you tick the box, in the keychain of the system (Keychain on macOS, Secret Service on Linux), never in a file, and only once the machine accepted it. The settings forget them all. The fingerprint of a new machine is shown before anything is sent to it; a machine whose fingerprint changed is refused.

One connection to each machine serves for everything, and ends with the editor.

## Build

```sh
cargo test
cargo build --release && mkdir -p bin && cp target/release/remote bin/
```

## License

MIT
