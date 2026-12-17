# VNote

AI-powered video note-taking desktop application built with Tauri 2.

## Features

- Upload videos with optional subtitles
- AI-powered note generation from video content
- Support for multiple video formats including TS (MPEG Transport Stream)
- RAG-based Q&A with video subtitles
- Local knowledge base MCP server for external AI clients

## Knowledge Base MCP Server

VNote can expose its local knowledge base to external MCP clients over Streamable HTTP.

1. Open **设置 → MCP 服务** and enable the server.
2. The default endpoint is `http://127.0.0.1:8765/mcp` (configurable, localhost-only). An optional access token adds `Authorization: Bearer <token>`.
3. Connect any Streamable HTTP MCP client (for example Claude Code, Cursor, or Cherry Studio) with the JSON snippet shown on the page.

Exposed read-only tools:

| Tool | Description |
|------|-------------|
| `knowledge_base_search` | Hybrid vector + BM25 retrieval over knowledge chunks |
| `knowledge_base_list_notes` | List notes with filters and pagination |
| `knowledge_base_get_note` | Read selected sections of a note |
| `knowledge_base_list_collections` | List collections and item counts |
| `knowledge_base_get_stats` | Knowledge base statistics |
| `knowledge_base_chat` | Answer with VNote's configured model based on knowledge evidence |

`knowledge_base_chat` supports both UI modes via `mode`: `standard` (default) and `agent` (multi-step planning and retrieval, `step_budget` 2-4). It also accepts `images` as an array of data URLs or absolute local file paths (up to 8 images, 10 MB each, supports png/jpeg/gif/webp/bmp/tiff; requires a vision-capable model).

The full in-app documentation (tool parameters, mode details, image examples, and curl sample) is available under **设置 → MCP 服务 → 使用文档**.

## Prerequisites

### FFmpeg (Required for TS video support)

VNote requires FFmpeg to convert TS video files. Install it based on your operating system:

**Windows:**
1. Download FFmpeg from https://ffmpeg.org/download.html
2. Extract and add the `bin` folder to your system PATH
3. Verify installation: `ffmpeg -version`

**macOS:**
```bash
brew install ffmpeg
```

**Linux (Ubuntu/Debian):**
```bash
sudo apt install ffmpeg
```

**Linux (Fedora):**
```bash
sudo dnf install ffmpeg
```

## Development

```bash
# Install dependencies
npm install

# Run development server
npm run tauri dev

# Build for production
npm run tauri build
```

## Tech Stack

- **Frontend**: React 19, TypeScript, Vite, Tailwind CSS
- **Backend**: Rust, Tauri 2
- **Database**: SQLite (via rusqlite)
