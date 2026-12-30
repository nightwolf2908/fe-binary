# fe

A fast file explorer for the Linux terminal, written in Rust. It can also be the
**file chooser of your desktop apps**: when Chrome asks for a file to upload, you pick it in `fe`.

![fe browsing a project](assets/browse.png)

## Features

- **Two panels**: the file list, and a live preview of text files and folders.
- **Find files and jump to them**: results appear as you type, best matches first. Search below the
  current folder or the whole system.
- **Safe by design**: pasting and renaming never overwrite anything, and deleting always goes to the trash.
- **Background copies** with a progress bar, size and speed.
- **File chooser for other apps** through `xdg-desktop-portal`.
- **Stays where you leave it**: with the included fish function, quitting keeps your shell in the last folder.
- Uses your terminal's own colors.

## Install

### Download

Get the archive from the [latest release](https://github.com/nightwolf2908/fe-binary/releases/latest).
The binary is static, so it runs on any x86_64 Linux distribution.

```sh
tar xzf fe-x86_64-linux.tar.gz
cd fe-x86_64-linux
./install.sh
```

### Build from source

You need a recent stable [Rust](https://rustup.rs) toolchain.

```sh
git clone https://github.com/nightwolf2908/fe-binary
cd fe-binary
./install.sh
```

Both install `fe` to `~/.local/bin` and the fish function to `~/.config/fish/functions`.
No root needed. Make sure `~/.local/bin` is in your `PATH`.

Moving files to the trash uses `gio` (part of GLib), and opening files in their default app uses
`xdg-open`. Most desktops already have both.

## Usage

```sh
fe            # current folder
fe ~/Music    # another folder
```

| Key | Action |
|---|---|
| `↑` `↓` or `j` `k` | move (wraps around) |
| `←`, `h` or `Backspace` | parent folder |
| `→`, `l` or `Enter` | enter folder or open file |
| `g` `G` | top, bottom |
| `~` | home folder |
| `J` `K` | scroll the preview |
| `f` | find files below this folder |
| `F` | find files from `/` |
| `/` | filter this folder |
| `e` `o` | open in your editor, in the default app |
| `Space` `a` | mark, mark all |
| `y` `x` `p` | copy, cut, paste |
| `d` | move to trash |
| `r` | rename |
| `n` `N` | new file, new folder |
| `.` | show or hide hidden files |
| `s` `S` | change sort order, reverse it |
| `Esc` | clear marks or filter |
| `q` | quit and stay in this folder |
| `Q` | quit without changing folder |
| `?` | help |

Text files open in `$VISUAL` or `$EDITOR`. Hidden files are left out of searches unless they are shown.

### Changing folder on quit

The fish function does this for you. For bash or zsh, add this to your shell's configuration:

```sh
fe() {
    local tmp dir
    tmp=$(mktemp) || return
    command fe --cd-file "$tmp" "$@"
    dir=$(cat -- "$tmp")
    rm -f -- "$tmp"
    if [ -d "$dir" ]; then cd -- "$dir"; fi
}
```

## Use it as your file chooser

![Choosing a file to upload from Chrome](assets/picker.png)

```sh
./install.sh --default        # turn it on
./install.sh --undo-default   # go back to what you had
```

This also makes `fe` the default app for opening folders. Restart your apps afterwards.

| The app wants | What to do |
|---|---|
| One file | `Enter` on it |
| Several files | mark them with `Space`, then `Enter` |
| A folder | `c` for the highlighted one, `C` for the current one |
| To save a file | `c`, type the name, `Enter`; it asks before replacing a file |
| Nothing after all | `q` cancels |

If the app only accepts some file types, only those are shown. `t` changes the type or shows everything.

Good to know:

- It needs `xdg-desktop-portal`, and only works in apps that use it to ask for files. It has been
  tested with Google Chrome on GNOME.
- Firefox usually needs `widget.use-xdg-desktop-portal.file-picker` set to `1` in `about:config`.
- "Show in folder" may still open your previous file manager.
- The window opens in the first terminal found among GNOME Console, Ghostty, Kitty, foot, Alacritty,
  WezTerm, Konsole, GNOME Terminal and xterm. Only GNOME Console has been tested. Set `FE_TERMINAL`
  in your session's environment to use another one, for example `FE_TERMINAL="alacritty -e"`.

## Development

```sh
cargo test
cargo clippy --all-targets
```

## License

[MIT](LICENSE)
