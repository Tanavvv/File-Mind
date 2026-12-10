import { useState } from "react";
import type { ScanProgress, ScanSummary, VaultSnapshot } from "../storage/useFileVault";

type Props = {
  snapshot: VaultSnapshot;
  busy: boolean;
  scanning: boolean;
  progress?: ScanProgress;
  error?: string;
  onRegister: (candidate: VaultSnapshot["candidates"][number]) => Promise<unknown>;
  onScan: () => Promise<ScanSummary>;
  onCancelScan: () => Promise<void>;
  onRefresh: () => Promise<void>;
};

function formatBytes(bytes: number) {
  if (!bytes) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = bytes; let unit = 0;
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit += 1; }
  return `${size.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

function FileVaultPanel({ snapshot, busy, scanning, progress, error, onRegister, onScan, onCancelScan, onRefresh }: Props) {
  const connected = snapshot.connected;
  const [scanSummary, setScanSummary] = useState<ScanSummary>();
  return (
    <section className="vault-panel" aria-live="polite">
      <div className="vault-panel__summary">
        <p className="eyebrow">FILE VAULT / LOCAL STORAGE</p>
        <h2>{connected ? snapshot.label || "File Vault" : snapshot.status === "identity-mismatch" ? "Drive identity mismatch" : snapshot.registered ? "File Vault disconnected" : "Choose an external drive"}</h2>
        <p>{connected
          ? `${snapshot.mountPath} · ${formatBytes(snapshot.freeBytes)} available`
          : snapshot.registered
            ? "Reconnect the registered volume to use its private index. No replacement drive has been selected."
            : "Choose a removable volume to register it. Filemind will create a private .filemind folder; your files will stay where they are."}</p>
        {snapshot.status === "identity-mismatch" && <p className="vault-panel__error">The mounted volume identity does not match the registration. Storage actions are blocked.</p>}
        {error && <p className="vault-panel__error" role="alert">{error}</p>}
      </div>
      {connected ? (
        <div className="vault-panel__actions">
          <div><span className="eyebrow">METADATA CATALOG</span><strong>{snapshot.indexedFiles.toLocaleString()} files indexed</strong></div>
          <button type="button" className="vault-action" disabled={busy} onClick={() => { setScanSummary(undefined); void onScan().then(setScanSummary).catch(() => undefined); }}>{scanning ? "Indexing…" : "Index file names"}</button>
          {scanning && (
            <div className="vault-scan-progress" role="status" aria-live="polite">
              <span>
                {progress
                  ? `${progress.filesDiscovered.toLocaleString()} files discovered · ${progress.filesIndexed.toLocaleString()} indexed · ${progress.directoriesVisited.toLocaleString()} folders visited`
                  : "Starting file name indexing…"}
                {progress?.currentPath && <small>{progress.currentPath}</small>}
              </span>
              <button type="button" className="vault-action" onClick={() => void onCancelScan().catch(() => undefined)}>Cancel scan</button>
            </div>
          )}
          {scanSummary && (
            <div className={`vault-scan-report vault-scan-report--${scanSummary.status}`} role="status">
              <p>
                {scanSummary.status === "complete" ? "Scan complete" : scanSummary.status === "partial" ? "Partial scan" : scanSummary.status === "cancelled" ? "Scan cancelled" : "Scan failed"}:
                {" "}{scanSummary.filesDiscovered.toLocaleString()} files discovered, {scanSummary.indexedFiles.toLocaleString()} indexed.
                {scanSummary.filesSkipped > 0 && ` ${scanSummary.filesSkipped.toLocaleString()} files skipped.`}
                {scanSummary.skippedDirectories > 0 && ` ${scanSummary.skippedDirectories.toLocaleString()} directories skipped.`}
                {scanSummary.failedEntries > 0 && ` ${scanSummary.failedEntries.toLocaleString()} other filesystem errors.`}
              </p>
              {scanSummary.issues.length > 0 && (
                <details>
                  <summary>Show skipped paths and reasons</summary>
                  <ul>
                    {scanSummary.issues.map((issue, index) => (
                      <li key={`${issue.relativePath}-${index}`}><strong>{issue.relativePath || "File Vault root"}</strong>: {issue.reason}</li>
                    ))}
                  </ul>
                  {(scanSummary.skippedDirectories + scanSummary.failedFiles + scanSummary.failedEntries) > scanSummary.issues.length
                    && <p>Showing the first {scanSummary.issues.length} issues. All issues are recorded in the catalog.</p>}
                </details>
              )}
            </div>
          )}
          <p>Search currently matches file names and paths only. File contents, OCR and visual or semantic search are not available in this build.</p>
        </div>
      ) : !snapshot.registered && snapshot.candidates.length > 0 ? (
        <div className="vault-candidates">
          <p className="eyebrow">REMOVABLE VOLUMES</p>
          {snapshot.candidates.map((candidate) => (
            <article className="vault-candidate" key={candidate.volumeId}>
              <div><strong>{candidate.label || "Removable drive"}</strong><span>{candidate.mountPath} · {formatBytes(candidate.totalBytes)} · {candidate.volumeId}</span></div>
              <button type="button" className="vault-action" disabled={busy} onClick={() => void onRegister(candidate).catch(() => undefined)}>{busy ? "Registering…" : "Register this drive"}</button>
            </article>
          ))}
        </div>
      ) : !snapshot.registered ? (
        <div className="vault-panel__no-drive"><p className="vault-panel__quiet">No removable volumes are currently available. Connect an external drive, then refresh the list.</p><button className="vault-action" type="button" disabled={busy} onClick={() => void onRefresh()}>{busy ? "Checking…" : "Refresh drive list"}</button></div>
      ) : null}
      <p className="vault-panel__footnote">Registration records the drive identity on this PC. The catalog and Filemind-managed metadata remain on the external volume.</p>
    </section>
  );
}

export default FileVaultPanel;
