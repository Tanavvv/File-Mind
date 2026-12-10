import { useState } from "react";
import type { SearchResult, VaultSnapshot } from "../storage/useFileVault";

function FileBrowser({ vault, onSearch }: { vault: VaultSnapshot; onSearch: (query: string) => Promise<SearchResult[]> }) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<SearchResult[]>([]);
  const [searched, setSearched] = useState(false);
  const [error, setError] = useState<string>();
  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!vault.connected || !query.trim()) return;
    setError(undefined);
    try { setResults(await onSearch(query)); setSearched(true); }
    catch (cause) { setError(String(cause)); }
  };
  return (
    <section className="file-browser" aria-label="Files">
      <div className="file-browser__location" aria-label="Current location">
        <span>LOCATION</span>
        <span>{vault.connected ? `File Vault · ${vault.mountPath}` : "File Vault disconnected"}</span>
      </div>
      <form className="file-search" onSubmit={submit}>
        <input aria-label="Search file names and paths" value={query} onChange={(event) => setQuery(event.target.value)} placeholder="Search file names and paths" disabled={!vault.connected} />
        <button type="submit" disabled={!vault.connected || !query.trim()}>Search</button>
      </form>
      <p className="file-search__note">Deterministic file name and path matching. File contents and semantic search are not indexed.</p>
      <div className="file-browser__columns" aria-hidden="true">
        <span>Name</span>
        <span>Type</span>
        <span>Size</span>
        <span>Modified</span>
      </div>
      {error && <p className="vault-panel__error" role="alert">{error}</p>}
      {results.length > 0 ? <div className="file-results" role="list" aria-label="Search results">
        {results.map((item) => <div className="file-result" role="listitem" key={item.relativePath}>
          <span><strong>{item.name}</strong><small>{item.relativePath}</small></span><span>{item.extension || "File"}</span><span>{formatSize(item.size)}</span><span>{item.modifiedUnix ? new Date(item.modifiedUnix * 1000).toLocaleDateString() : "—"}</span>
        </div>)}
      </div> : <div className="file-browser__empty">
        <span className="empty-mark" aria-hidden="true">
          <svg viewBox="0 0 40 40" fill="none">
            <path d="M7 12.5h10l3 3h13v14H7v-17Z" />
            <path d="M7 16h26" />
          </svg>
        </span>
        <h2>{!vault.connected ? "Connect File Vault to search" : searched ? "No matching files" : "Search the metadata catalog"}</h2>
        <p>{!vault.connected ? "File browsing is available only while the registered File Vault is connected." : searched ? "No indexed file name or path matched that search." : "Search matches the file names and paths from the metadata index."}</p>
        <p className="file-browser__note">{vault.connected ? `${vault.indexedFiles.toLocaleString()} file names indexed.` : "No file data is read from this PC."}</p>
      </div>}
    </section>
  );
}

function formatSize(size: number) {
  if (size < 1024) return `${size} B`;
  const units = ["KB", "MB", "GB", "TB"]; let value = size; let unit = -1;
  do { value /= 1024; unit += 1; } while (value >= 1024 && unit < units.length - 1);
  return `${value.toFixed(1)} ${units[unit]}`;
}

export default FileBrowser;
