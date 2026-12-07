# Remote Files — an Ardoise Editor plugin

Files of another machine, over SSH, in [Ardoise Editor](https://github.com/ardoise-editor/ardoise). The system's `ssh` does the work: keys, the agent and `~/.ssh/config` apply. Give `user@host` and a folder in its panel, pick a file: a copy is kept here and opened like any file, and sent back at each save. `user@host:/path/file` opens that file at once; `host:2222`, `host:~/folder` and `ssh://user@[::1]:2222/path` work too.

The machine needs a POSIX `sh`, whatever the shell of the user is. A file is written once all its bytes are there, in place: it keeps its owner, its rights and its links. If it changed on the machine since, nothing is overwritten: merge the two versions, send yours or take the server's.

## Build

```sh
cargo test
cargo build --release && mkdir -p bin && cp target/release/remote bin/
```

## License

MIT
