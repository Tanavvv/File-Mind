# Tauri + React + Typescript

This template should help get you started developing with Tauri, React and Typescript in Vite.

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)

## File Vault indexing and recovery

Ordinary File Vault indexing excludes `.filemind`, `$RECYCLE.BIN`, and `System Volume Information`; inaccessible locations and files are recorded as scan issues while accessible siblings continue to be indexed. The Windows Recycle Bin is not a normal indexed directory.

Recently Deleted is not implemented yet. It should be built as a separate subsystem using the Windows Recycle Bin / Shell APIs to enumerate deleted-item metadata and restore items safely. It must handle missing original locations and restore conflicts, and require explicit confirmation before any permanent deletion. Do not inspect or modify protected Recycle Bin internals directly.
