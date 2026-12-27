# RE Engine Package Tools

Rust libraries and a command line for the packages of RE Engine games: unpack, pack, browse, search and convert.

Structural analysis and algorithms are derived from project [Ekey/REE.PAK.Tool](https://github.com/Ekey/REE.PAK.Tool). Thanks for your work!

The unpack tool needs file list to work (`.list` files), you can get full list files here: [https://github.com/Ekey/REE.PAK.Tool/tree/main/Projects](https://github.com/Ekey/REE.PAK.Tool/tree/main/Projects), and put them in `assets/filelist` folder.

> [!NOTE]
> Some data sources used by this tool do not originate from this repository.

## Crates

| Crate | |
| --- | --- |
| `ree-pak-core` | Reads and writes `PAK` files |
| `ree-pak-browser` | A game's paks merged as the game sees them: browsing, search, conversion |
| `ree-formats`, `ree-rsz` | Readers of meshes, materials, motions, messages and objects |
| `ree-export` | Writes models as glTF and FBX |
| `ree-pak-cli` | Command line |

The app with a window is [eigeen/ree-pak-gui](https://github.com/eigeen/ree-pak-gui).

## Command line

```
Usage: ree-pak-cli.exe <COMMAND>

Commands:
  prepare          Download or update the name list and the object types of a game
  ls               List a folder of the game
  find             Find files by path
  search           Search the messages and the objects of all files
  info             Show where a file comes from, its size and the paks it overrides
  read             Print what a file holds as JSON
  export           Write files or folders to disk, as they are or converted
  preview          Write a texture as a PNG of a limited size
  replace-texture  Make the files of a mod that shows another picture in place of a texture
  unpack           Unpack a PAK file
  dump-info        Dump PAK information
  pack             Pack files into a PAK file
```

### Browse a game

These commands take the game folder with `--game`, or from the variable `REE_GAME_DIR`. Which game it is, is told by its executable; its name list and object types are downloaded when first needed and kept in `--cache` (`REE_PAK_CACHE`).

```
set REE_GAME_DIR=C:\Program Files (x86)\Steam\steamapps\common\Dragons Dogma 2

ree-pak-cli find "ch00.*ALBD" --regex --kind tex
ree-pak-cli search "dragon" --scope messages --language en
ree-pak-cli read natives/STM/Message/Cutscene/cs1700.msg.24 --language en,ja
ree-pak-cli export natives/STM/Character/_kit/_equipment/backpack -o out --format glb
ree-pak-cli replace-texture natives/STM/Gui/ui09/ui0901/logo_IAM.tex.251211553 logo.png -o MyMod
ree-pak-cli pack -i MyMod -o MyMod.pak
```

`export` writes files as they are, or as `png`, `dds`, `glb`, `fbx` or `json`. `replace-texture` keeps the size and format of the texture and writes its part under `streaming/` too.

Name lists come from [ree-pak-gui-update](https://github.com/eigeen/ree-pak-gui-update) and [REE-Lib-Resources](https://github.com/kagenocookie/REE-Lib-Resources), object types from [REasy](https://github.com/seifhassine/REasy).

### Unpack

Unpack a `PAK` file. The process is like unpacking a `ZIP` file, but with some additional features.

```
Unpack a PAK file

Usage: ree-pak-cli.exe unpack [OPTIONS] --project <PROJECT>

Options:
  -p, --project <PROJECT>
          Game project name or list file path, e.g. "MHRS_PC_Demo", "./MHRS_PC_Demo.list"

  -i, --input <INPUT>
          Input PAK file path

      --input-list <INPUT_LIST>
          Input PAK list file path (UTF-8 text, one path per line)

  -o, --output <OUTPUT>
          Output directory path

      --backend <BACKEND>
          PAK reading backend. `legacy` uses regular file I/O; `mmap` uses memory mapping

          Possible values:
          - mmap:   Use `memmap2` memory mapping (default)
          - legacy: Use regular file I/O (legacy mode)

          [default: mmap]

  -f, --filter <FILTER>
          Regex patterns to filter files to unpack by file path

      --ignore-error
          Ignore errors during unpacking files

      --override
          Override existing files

      --skip-unknown
          Skip files with an unknown path while unpacking

      --test
          Test mode: extract in memory, do not write to disk

      --strict-feature-flags
          Treat unsupported pak feature flags as an error (default: warn and ignore)
```

### Pack

Pack files and folders into a `PAK` file. The process is like packing a `ZIP` file, but with some additional features.

You should ensure that the input directory is well organized, the packer will locate the *start of path* and preserve the *internal* directory structure.

```
Usage: ree-pak-cli.exe pack [OPTIONS] --input <INPUT>

Options:
  -i, --input <INPUT>    Input directory path
  -o, --output <OUTPUT>  Output PAK file path
      --override         Override existing file
  -h, --help             Print help
```

#### Behavior

For example, if you have the following directory structure and input directory is `MyExcellentMod`:

`MyExcellentMod/natives/STM/streaming/Art/Model/Character/ch03/002/001/2/textures/ch03_002_0012_ALBD.tex.241106027`

Then the packer will locate the `natives/` and trim any path before it, resulting in a file path like:

`natives/STM/streaming/Art/Model/Character/ch03/002/001/2/textures/ch03_002_0012_ALBD.tex.241106027`

Files outside `natives/`, such as `modinfo.ini`, are left out, and so are other folders than `_Unknown/`, where `unpack` puts the files it has no path for. Without a `natives/` folder nothing is packed.

The output is written under another name first, so a failed run does not leave a broken `PAK` or touch the former one.

#### Tips

If you have only one input to pack, you can drag-and-drop the folder onto the executable file. The tool will generate an output pak file with default name and options.

### Dump Info

Dump information of a `PAK` file. The output is a JSON file that contains the pak TOC, file entries and file paths.

In other words, the output contains all the data except the actual file contents, even including unknown fields.

```
Usage: ree-pak-cli.exe dump-info [OPTIONS] --project <PROJECT> --input <INPUT>

Options:
  -p, --project <PROJECT>  Game project name, e.g. "MHRS_PC_Demo"
  -i, --input <INPUT>      Input PAK file path
  -o, --output <OUTPUT>    Output file path
      --override           Override existing files
  -h, --help               Print help
```

## Benchmarks

Tested on my PC for reference.

Test file: MHRS Demo

| Tool | Version | Time | Notes |
| --- | --- | --- | --- |
| RETool | - | 249 s | - |
| [REE.Unpacker](https://github.com/Ekey/REE.PAK.Tool) | 20240921 | 84 s | - |
| REE.Unpacker (No Logging) | 20240921 | 76 s | - |
| MHRUnpack | v1.2 | 218 s (Single Thread)<br>136 s (Multi Thread) | High CPU usage, but not very fast.<br>Has GUI. |
| [ree-pak-cli](https://github.com/eigeen/ree-pak-rs) | v0.1.0 | 25 s | - |
| [ree-pak-cli](https://github.com/eigeen/ree-pak-rs) | v0.2.10 | 20 s | - |
