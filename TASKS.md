# Filemind

**A local-first file assistant for Windows.**

Filemind is a desktop application designed to make personal file storage and discovery more organized. Its foundation is built around a connected external storage device called **File Vault**, with an emphasis on local data, explicit device identity, and safe storage operations.

The project is built with Tauri, React, TypeScript, and Rust.

## Core principles

- **Local-first:** Filemind's storage and indexing foundation is designed around local devices and local data.
- **Identity-aware storage:** Drive letters alone are not treated as reliable device identities.
- **Metadata-only indexing:** The current indexing system catalogs file metadata without reading file contents.
- **Deterministic search:** Basic file discovery works without depending on an AI service.
- **Honest state:** The application should reflect verified device and indexing states rather than displaying fabricated activity or results.

## Current functionality

- Windows volume discovery using volume identity information.
- File Vault registration with identity validation.
- Private application-owned storage on the selected volume.
- Versioned SQLite catalog.
- Metadata-only file indexing.
- Deterministic, case-insensitive filename and path search.
- Guarded storage operations.
- Windows native safe-eject requests.
- React interface connected to backend File Vault state.
- Orb interface with connected and disconnected states.

## Current limitations

- Search currently matches filenames and paths; natural-language semantic search is not implemented.
- File contents are not currently indexed or read for search.
- OCR and visual image understanding are not implemented.
- Recently Deleted is not implemented.
- The current indexing foundation does not provide AI-powered discovery.

## Technology stack

| Layer | Technologies |
|---|---|
| Desktop framework | Tauri 2 |
| Frontend | React, TypeScript |
| Build tooling | Vite |
| Backend | Rust |
| Database | SQLite |
| Orb rendering | Three.js |
| Package manager | pnpm |

## Development

### Requirements

- Windows
- Node.js
- pnpm
- Rust toolchain
- Microsoft C++ Build Tools
- Tauri development prerequisites

### Setup

Clone the repository and install dependencies:

```powershell
git clone https://github.com/Tanavvv/File-Mind.git
cd File-Mind
pnpm install
```

Start the Tauri development application:

```powershell
pnpm tauri dev
```

Build the frontend:

```powershell
pnpm build
```

Run the Rust checks from the `src-tauri` directory:

```powershell
cd src-tauri
cargo check
```

## Project structure

```text
File-Mind/
├── filemind-orb-playground2/
├── public/
├── src/
│   ├── components/
│   ├── orb/
│   └── storage/
├── src-tauri/
│   └── src/
├── package.json
└── README.md
```

The separate orb playground contains an independent Three.js experiment and its source code.

## Project status

Filemind is under active development. Its current focus is the Windows File Vault foundation, storage reliability, metadata indexing, and the desktop experience.

Features described as future work or limitations should not be assumed to be implemented.

---

**Repository:** [Tanavvv/File-Mind](https://github.com/Tanavvv/File-Mind)