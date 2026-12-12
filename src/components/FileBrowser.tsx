import { useState } from "react";
import type { SearchResult, VaultSnapshot } from "../storage/useFileVault";

function FileBrowser({
  vault,
  onSearch,
}: {
  vault: VaultSnapshot;
  onSearch: (query: string) => Promise<SearchResult[]>;
}) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<SearchResult[]>([]);
  const [searched, setSearched] = useState(false);
  const [error, setError] = useState<string>();

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!vault.connected || !query.trim()) return;
    setError(undefined);
    try {
      setResults(await onSearch(query));
      setSearched(true);
    } catch (cause) {
      setResults([]);
      setSearched(true);
      setError(String(cause));
    }
  };

  return (
    <section className="file-browser vault-search" aria-labelledby="vault-search-title">
      <header className="vault-search__header">
        <div>
          <p className="eyebrow">FILE VAULT / CATALOG SEARCH</p>
          <h2 id="vault-search-title">Search indexed names and paths</h2>
        </div>
        <span className="vault-search__indexed">
          {vault.indexedFiles.toLocaleString()} indexed
        </span>
      </header>
      <form className="file-search" onSubmit={submit}>
        <label className="visually-hidden" htmlFor="vault-catalog-query">
          Search file names and paths
        </label>
        <input
          id="vault-catalog-query"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Search file names and paths"
        />
        <button type="submit" disabled={!query.trim()}>
          Search catalog
        </button>
      </form>
      <p className="file-search__note">
        Matches file names and paths only. File contents, OCR, image analysis and semantic search are not available.
      </p>
      {error && <p className="vault-panel__error" role="alert">{error}</p>}
      {results.length > 0 ? (
        <>
          <p className="vault-search__result-count" role="status">
            {results.length.toLocaleString()} matching {results.length === 1 ? "item" : "items"}
          </p>
          <div className="file-browser__columns" aria-hidden="true">
            <span>Name</span>
            <span>Type</span>
            <span>Size</span>
            <span>Modified</span>
          </div>
          <div className="file-results" role="list" aria-label="File Vault search results">
            {results.map((item) => (
              <div className="file-result" role="listitem" key={item.relativePath}>
                <span>
                  <strong>{item.name}</strong>
                  <small>{item.relativePath}</small>
                </span>
                <span>{item.extension || "File"}</span>
                <span>{formatSize(item.size)}</span>
                <span>{item.modifiedUnix ? new Date(item.modifiedUnix * 1000).toLocaleDateString() : "—"}</span>
              </div>
            ))}
          </div>
        </>
      ) : (
        <div className="vault-search__empty" role={searched && !error ? "status" : undefined}>
          <span className="empty-mark" aria-hidden="true">
            <svg viewBox="0 0 40 40" fill="none">
              <path d="M7 12.5h10l3 3h13v14H7v-17Z" />
              <path d="M7 16h26" />
            </svg>
          </span>
          <p>
            {error
              ? "The catalog search could not be completed."
              : searched
                ? "No indexed file name or path matched that search."
                : "Search the registered drive’s metadata catalog."}
          </p>
        </div>
      )}
    </section>
  );
}

function formatSize(size: number) {
  if (size < 1024) return `${size} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = size;
  let unit = -1;
  do {
    value /= 1024;
    unit += 1;
  } while (value >= 1024 && unit < units.length - 1);
  return `${value.toFixed(1)} ${units[unit]}`;
}

export default FileBrowser;
