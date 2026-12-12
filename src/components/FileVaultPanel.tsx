import { useEffect, useState } from "react";
import type {
  EjectWorkflowSnapshot,
  ScanProgress,
  ScanSummary,
  VaultSnapshot,
} from "../storage/useFileVault";

type Props = {
  snapshot: VaultSnapshot;
  busy: boolean;
  scanning: boolean;
  progress?: ScanProgress;
  error?: string;
  ejectWorkflow: EjectWorkflowSnapshot;
  ejectWorkflowLoaded: boolean;
  onPrepareEjectVault: () => Promise<void>;
  onRegister: (candidate: VaultSnapshot["candidates"][number]) => Promise<unknown>;
  onScan: () => Promise<ScanSummary>;
  onCancelScan: () => Promise<void>;
  onRefresh: () => Promise<void>;
};

function formatBytes(bytes: number) {
  if (!Number.isFinite(bytes) || bytes < 0) return "Unavailable";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let size = bytes;
  let unit = -1;
  do {
    size /= 1024;
    unit += 1;
  } while (size >= 1024 && unit < units.length - 1);
  return `${size.toFixed(1)} ${units[unit]}`;
}

function scanLabel(summary: ScanSummary) {
  switch (summary.status) {
    case "complete": return "Complete";
    case "partial": return "Partial";
    case "cancelled": return "Cancelled";
    case "failed": return "Failed";
  }
}

function FileVaultPanel({
  snapshot,
  busy,
  scanning,
  progress,
  error,
  ejectWorkflow,
  ejectWorkflowLoaded,
  onPrepareEjectVault,
  onRegister,
  onScan,
  onCancelScan,
  onRefresh,
}: Props) {
  const connected = snapshot.connected;
  const [scanSummary, setScanSummary] = useState<ScanSummary>();
  const [refreshing, setRefreshing] = useState(false);
  const hasCapacity = snapshot.totalBytes > 0
    && snapshot.freeBytes >= 0
    && snapshot.freeBytes <= snapshot.totalBytes;
  const usedBytes = hasCapacity ? snapshot.totalBytes - snapshot.freeBytes : 0;
  const usedPercent = hasCapacity
    ? Math.round((usedBytes / snapshot.totalBytes) * 100)
    : 0;
  const panelError = error ?? snapshot.error;

  useEffect(() => {
    if (!connected) setScanSummary(undefined);
  }, [connected]);

  const ejectStatus = !ejectWorkflowLoaded
    ? "Checking the current safe-removal state…"
    : ejectWorkflow.phase === "preparing"
      ? ejectWorkflow.progress ?? "Releasing Filemind's access to the drive…"
      : ejectWorkflow.phase === "prepared"
        ? ejectWorkflow.error ?? "Filemind has released its access. Confirm the request in the dialog."
        : ejectWorkflow.phase === "ejecting"
          ? ejectWorkflow.progress ?? "Waiting for Windows to safely remove the drive…"
          : "The drive stays connected until Windows confirms safe removal.";
  const ejectButtonLabel = !ejectWorkflowLoaded
    ? "Checking…"
    : ejectWorkflow.phase === "preparing"
      ? "Preparing…"
      : ejectWorkflow.phase === "prepared"
        ? "Awaiting confirmation"
        : ejectWorkflow.phase === "ejecting"
          ? "Ejecting…"
          : "Prepare safe eject";
  const refreshConnection = () => {
    setRefreshing(true);
    void onRefresh().catch(() => undefined).finally(() => setRefreshing(false));
  };

  return (
    <section className="vault-panel" aria-label="File Vault storage management">
      {connected ? (
        <>
          <section className="vault-overview" aria-labelledby="vault-drive-title">
            <div className="vault-overview__identity">
              <p className="eyebrow">FILE VAULT / REGISTERED VOLUME</p>
              <span className="vault-connection vault-connection--connected">
                <span className="vault-connection__mark" aria-hidden="true" />
                Connected · registered volume
              </span>
              <h2 id="vault-drive-title">{snapshot.label || "File Vault"}</h2>
              <p className="vault-overview__path">{snapshot.mountPath ?? "Mount path unavailable"}</p>
            </div>
            <div className="vault-capacity" aria-label="File Vault storage capacity">
              {hasCapacity ? (
                <>
                  <span className="eyebrow">AVAILABLE SPACE</span>
                  <strong>{formatBytes(snapshot.freeBytes)}</strong>
                  <span className="vault-capacity__total">of {formatBytes(snapshot.totalBytes)} total</span>
                  <div
                    className="vault-capacity__meter"
                    role="meter"
                    aria-label="Storage used"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={usedPercent}
                    aria-valuetext={`${formatBytes(usedBytes)} used of ${formatBytes(snapshot.totalBytes)}`}
                  >
                    <span style={{ width: `${usedPercent}%` }} />
                  </div>
                  <span className="vault-capacity__used">{formatBytes(usedBytes)} used</span>
                </>
              ) : (
                <>
                  <span className="eyebrow">STORAGE CAPACITY</span>
                  <strong className="vault-capacity__unavailable">Unavailable</strong>
                  <span className="vault-capacity__total">Capacity information could not be read.</span>
                </>
              )}
            </div>
          </section>

          <section className="vault-catalog" aria-labelledby="vault-catalog-title">
            <div className="vault-catalog__heading">
              <div>
                <p className="eyebrow">METADATA CATALOG</p>
                <h3 id="vault-catalog-title">Indexed file names</h3>
              </div>
              <span className={`vault-index-state${scanning ? " vault-index-state--active" : ""}`} role="status">
                <span aria-hidden="true" />
                {scanning ? "Indexing in progress" : "Ready to index"}
              </span>
            </div>
            <div className="vault-catalog__action">
              <div className="vault-catalog__count">
                <strong>{snapshot.indexedFiles.toLocaleString()}</strong>
                <span>files currently in the catalog</span>
              </div>
              <button
                type="button"
                className="vault-action vault-action--primary"
                disabled={busy}
                onClick={() => {
                  setScanSummary(undefined);
                  void onScan().then(setScanSummary).catch(() => undefined);
                }}
              >
                {scanning ? "Indexing…" : "Index file names"}
              </button>
            </div>
            {scanning && (
              <div className="vault-scan-progress" role="status" aria-live="polite">
                <div className="vault-scan-progress__copy">
                  <strong>
                    {progress
                      ? `${progress.filesDiscovered.toLocaleString()} discovered · ${progress.filesIndexed.toLocaleString()} indexed · ${progress.directoriesVisited.toLocaleString()} folders visited`
                      : "Starting file name indexing…"}
                  </strong>
                  {progress?.currentPath && <small>{progress.currentPath}</small>}
                </div>
                <button type="button" className="vault-action" onClick={() => void onCancelScan().catch(() => undefined)}>
                  Cancel scan
                </button>
              </div>
            )}
            {scanSummary && (
              <div className={`vault-scan-report vault-scan-report--${scanSummary.status}`} role="status">
                <p>
                  Latest scan · {scanLabel(scanSummary)} · {scanSummary.filesDiscovered.toLocaleString()} files discovered · {scanSummary.indexedFiles.toLocaleString()} indexed
                  {scanSummary.filesSkipped > 0 && ` · ${scanSummary.filesSkipped.toLocaleString()} files skipped`}
                  {scanSummary.skippedDirectories > 0 && ` · ${scanSummary.skippedDirectories.toLocaleString()} folders skipped`}
                  {scanSummary.failedEntries > 0 && ` · ${scanSummary.failedEntries.toLocaleString()} filesystem errors`}
                </p>
                {scanSummary.issues.length > 0 && (
                  <details>
                    <summary>Review scan issues</summary>
                    <ul>
                      {scanSummary.issues.map((issue, index) => (
                        <li key={`${issue.relativePath}-${index}`}>
                          <strong>{issue.relativePath || "File Vault root"}</strong>: {issue.reason}
                        </li>
                      ))}
                    </ul>
                    {(scanSummary.skippedDirectories + scanSummary.failedFiles + scanSummary.failedEntries) > scanSummary.issues.length
                      && <p>Showing the first {scanSummary.issues.length} issues. All issues are recorded in the catalog.</p>}
                  </details>
                )}
              </div>
            )}
            {panelError && <p className="vault-panel__error" role="alert">{panelError}</p>}
            <p className="vault-catalog__note">
              The catalog contains file names and paths only. File contents, OCR, image analysis and semantic search are not available.
            </p>
          </section>

          <section className="vault-eject" aria-labelledby="vault-eject-title">
            <div className="vault-eject__copy">
              <p className="eyebrow">DEVICE ACTION</p>
              <h3 id="vault-eject-title">Safely remove File Vault</h3>
              <p>{ejectStatus}</p>
            </div>
            <button
              type="button"
              className="vault-action vault-action--eject"
              disabled={!ejectWorkflowLoaded || ejectWorkflow.phase !== "idle"}
              onClick={() => void onPrepareEjectVault().catch(() => undefined)}
            >
              {ejectButtonLabel}
            </button>
          </section>

          <p className="vault-storage-note">
            Registration records this drive’s identity on this PC. Its catalog and Filemind-managed metadata stay on the external volume.
          </p>
        </>
      ) : (
        <section className="vault-disconnected" aria-labelledby="vault-disconnected-title">
          <p className="eyebrow">FILE VAULT / LOCAL STORAGE</p>
          <span className={`vault-connection${snapshot.status === "identity-mismatch" ? " vault-connection--warning" : ""}`}>
            <span className="vault-connection__mark" aria-hidden="true" />
            {snapshot.status === "identity-mismatch"
              ? "Identity mismatch"
              : snapshot.status === "unavailable"
                ? "Status unavailable"
                : snapshot.registered
                  ? "Disconnected"
                  : "Not registered"}
          </span>
          <h2 id="vault-disconnected-title">
            {snapshot.status === "identity-mismatch"
              ? "Drive identity could not be verified"
              : snapshot.status === "unavailable"
                ? "File Vault status unavailable"
                : snapshot.registered
                  ? "Reconnect your File Vault"
                  : snapshot.candidates.length > 0
                    ? "Choose an external drive"
                    : "No File Vault registered"}
          </h2>
          <p className="vault-disconnected__description">
            {snapshot.status === "identity-mismatch"
              ? "The mounted volume does not match the registered device. Storage actions remain blocked."
              : snapshot.status === "unavailable"
                ? "Filemind could not verify the registered state or inspect available drives. Refresh the drive status to try again."
                : snapshot.registered
                  ? "Reconnect the registered volume to access its catalog and storage controls. No replacement drive has been selected."
                  : snapshot.candidates.length > 0
                    ? "Select a removable volume to register it. Filemind will create a private .filemind folder; your existing files stay in place."
                    : "Connect an external drive, then refresh to check whether it is available for File Vault."}
          </p>
          {(snapshot.status === "identity-mismatch" || panelError) && (
            <p className="vault-panel__error" role="alert">
              {error ?? snapshot.error ?? "File Vault storage actions are blocked until the registered device can be verified."}
            </p>
          )}
          {snapshot.registered ? (
            <button className="vault-action" type="button" disabled={busy || refreshing} onClick={refreshConnection}>
              {busy || refreshing ? "Checking drive…" : "Refresh connection"}
            </button>
          ) : snapshot.status === "unavailable" ? (
            <button className="vault-action" type="button" disabled={busy || refreshing} onClick={refreshConnection}>
              {busy || refreshing ? "Checking drives…" : "Refresh drive status"}
            </button>
          ) : snapshot.candidates.length > 0 ? (
            <div className="vault-candidates">
              {snapshot.candidates.map((candidate) => {
                const hasCandidateCapacity = candidate.totalBytes > 0
                  && candidate.freeBytes <= candidate.totalBytes;
                return (
                  <article className="vault-candidate" key={candidate.volumeId}>
                    <div className="vault-candidate__details">
                      <strong>{candidate.label || "Removable drive"}</strong>
                      <span>{candidate.mountPath}</span>
                      <small>
                        {hasCandidateCapacity
                          ? `${formatBytes(candidate.freeBytes)} available of ${formatBytes(candidate.totalBytes)}`
                          : "Capacity information unavailable"}
                      </small>
                      <small className="vault-candidate__identity">Volume identity · {candidate.volumeId}</small>
                    </div>
                    <button
                      type="button"
                      className="vault-action"
                      disabled={busy}
                      onClick={() => void onRegister(candidate).catch(() => undefined)}
                    >
                      {busy ? "Registering…" : "Register drive"}
                    </button>
                  </article>
                );
              })}
            </div>
          ) : (
            <button className="vault-action" type="button" disabled={busy || refreshing} onClick={refreshConnection}>
              {busy || refreshing ? "Checking drives…" : "Refresh drive list"}
            </button>
          )}
          <p className="vault-storage-note">
            Registration records the selected drive’s identity on this PC. The catalog and Filemind-managed metadata remain on that external volume.
          </p>
        </section>
      )}
    </section>
  );
}

export default FileVaultPanel;
