import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type FilesystemLocation = {
  id: string;
  name: string;
  path: string | null;
  locationType: string;
  available: boolean;
  error?: string | null;
};

type DirectoryBreadcrumb = { name: string; path: string };
type DirectoryEntry = {
  name: string;
  path: string;
  isDirectory: boolean;
  isReparsePoint: boolean;
  isHidden: boolean;
  isSystem: boolean;
  extension?: string | null;
  size?: number | null;
  modifiedUnix?: number | null;
};
type DirectoryIssue = { path: string; message: string };
type DirectoryListing = {
  path: string;
  parentPath?: string | null;
  breadcrumbs: DirectoryBreadcrumb[];
  entries: DirectoryEntry[];
  issues: DirectoryIssue[];
};
type UniversalIndexProgress = {
  status: string;
  volumeId?: string | null;
  currentPath?: string | null;
  entriesIndexed: number;
  directoriesVisited: number;
  error?: string | null;
};
type UniversalIndexVolume = {
  id: string;
  label: string;
  rootPath: string;
  available: boolean;
  error?: string | null;
  syncStatus: string;
  lastIndexStatus?: string | null;
  lastIndexCompletedUnix?: number | null;
};

const activeIndexStatuses = new Set(["discovering", "indexing"]);
const terminalIndexStatuses = new Set(["complete", "partial", "cancelled", "failed"]);

function readableStatus(status: string) {
  return status.replace(/_/g, " ");
}

function UniversalIndexPanel() {
  const [volumes, setVolumes] = useState<UniversalIndexVolume[]>([]);
  const [progress, setProgress] = useState<UniversalIndexProgress>();
  const [volumesLoading, setVolumesLoading] = useState(true);
  const [volumesError, setVolumesError] = useState<string>();
  const [progressError, setProgressError] = useState<string>();
  const [actionError, setActionError] = useState<string>();
  const [action, setAction] = useState<"start" | "cancel">();
  const [cancelRequested, setCancelRequested] = useState(false);
  const isActive = activeIndexStatuses.has(progress?.status ?? "");

  const refreshVolumes = useCallback(async () => {
    setVolumesLoading(true);
    try {
      setVolumes(await invoke<UniversalIndexVolume[]>("get_universal_index_volumes"));
      setVolumesError(undefined);
    } catch (cause) {
      setVolumes([]);
      setVolumesError(String(cause));
    } finally {
      setVolumesLoading(false);
    }
  }, []);

  const refreshProgress = useCallback(async () => {
    try {
      setProgress(await invoke<UniversalIndexProgress>("get_universal_index_progress"));
      setProgressError(undefined);
    } catch (cause) {
      setProgressError(String(cause));
    }
  }, []);

  useEffect(() => {
    void refreshVolumes();
  }, [refreshVolumes]);

  useEffect(() => {
    if (progress?.status === "indexing"
      || (progress?.status && terminalIndexStatuses.has(progress.status))) {
      void refreshVolumes();
    }
    if (!isActive && progress !== undefined) {
      setCancelRequested(false);
      return;
    }

    let active = true;
    let polling = false;
    const poll = async () => {
      if (polling) return;
      polling = true;
      try {
        const next = await invoke<UniversalIndexProgress>("get_universal_index_progress");
        if (active) {
          setProgress(next);
          setProgressError(undefined);
        }
      } catch (cause) {
        if (active) setProgressError(String(cause));
      } finally {
        polling = false;
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), isActive ? 750 : 5000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [isActive, progress?.status, progress?.volumeId, progress !== undefined, refreshVolumes]);

  const start = async () => {
    setAction("start");
    setActionError(undefined);
    setCancelRequested(false);
    try {
      await invoke<void>("start_universal_indexing", { volumeId: null });
      await refreshProgress();
    } catch (cause) {
      setActionError(String(cause));
    } finally {
      setAction(undefined);
    }
  };

  const cancel = async () => {
    setAction("cancel");
    setActionError(undefined);
    try {
      await invoke<void>("cancel_universal_indexing");
      setCancelRequested(true);
    } catch (cause) {
      setActionError(String(cause));
    } finally {
      setAction(undefined);
    }
  };

  const currentVolume = volumes.find((volume) => volume.id === progress?.volumeId);
  const canStart = volumes.some((volume) => volume.available);
  const statusLabel = progress?.status
    ? readableStatus(progress.status)
    : "No indexing activity reported";

  return (
    <section className="universal-index" aria-labelledby="universal-index-title">
      <div className="universal-index__heading">
        <div>
          <p className="eyebrow">LOCAL METADATA INDEX</p>
          <h2 id="universal-index-title">Index this PC</h2>
        </div>
        <span className={`universal-index__status${isActive ? " universal-index__status--active" : ""}`} role="status">
          {statusLabel}
        </span>
      </div>
      <p className="universal-index__description">
        Index file and folder metadata on available volumes. File contents are not read.
      </p>
      <div className="universal-index__actions">
        {isActive ? (
          <button
            type="button"
            className="filesystem-back"
            disabled={action !== undefined || cancelRequested}
            onClick={() => void cancel()}
          >
            {cancelRequested ? "Cancelling…" : action === "cancel" ? "Requesting…" : "Cancel indexing"}
          </button>
        ) : (
          <button
            type="button"
            className="filesystem-back"
            disabled={action !== undefined || volumesLoading || !canStart}
            onClick={() => void start()}
          >
            {action === "start" ? "Starting…" : "Start indexing"}
          </button>
        )}
        {volumesLoading && <span role="status">Loading volume status…</span>}
      </div>
      {!volumesLoading && !volumesError && !canStart && (
        <p className="universal-index__description">
          Windows has not reported an available volume to index.
        </p>
      )}
      {isActive && progress && (
        <div className="universal-index__progress" role="status" aria-live="polite">
          {progress.volumeId && (
            <strong>{currentVolume?.label || currentVolume?.rootPath || progress.volumeId}</strong>
          )}
          {progress.status === "indexing" && (
            <span>
              {progress.entriesIndexed.toLocaleString()} entries indexed ·{" "}
              {progress.directoriesVisited.toLocaleString()} folders visited
            </span>
          )}
          {progress.currentPath && <small>{progress.currentPath}</small>}
        </div>
      )}
      {!isActive && progress?.status && terminalIndexStatuses.has(progress.status) && (
        <div className="universal-index__progress" role="status">
          {progress.error && <p className="filesystem-warning">{progress.error}</p>}
        </div>
      )}
      {progressError && <p className="filesystem-warning" role="alert">Could not read indexing progress: {progressError}</p>}
      {actionError && <p className="filesystem-warning" role="alert">{actionError}</p>}
      {volumesError && (
        <div className="filesystem-warning" role="alert">
          <p>Could not read volume indexing status: {volumesError}</p>
          <button type="button" className="filesystem-back" onClick={() => void refreshVolumes()}>
            Try again
          </button>
        </div>
      )}
      {!volumesLoading && volumes.length > 0 && (
        <details className="universal-index__volumes">
          <summary>Volume status ({volumes.length})</summary>
          <ul>
            {volumes.map((volume) => (
              <li key={volume.id}>
                <strong>{volume.label || volume.rootPath}</strong>
                <span>{volume.rootPath}</span>
                <span>{volume.available ? "Available" : "Unavailable"} · {readableStatus(volume.syncStatus)}</span>
                {volume.lastIndexStatus && <span>Last index: {readableStatus(volume.lastIndexStatus)}</span>}
                {volume.lastIndexCompletedUnix != null && (
                  <span>Last completed: {new Date(volume.lastIndexCompletedUnix * 1000).toLocaleString()}</span>
                )}
                {volume.error && <span className="universal-index__error">{volume.error}</span>}
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}

function formatSize(size?: number | null) {
  if (size == null) return "—";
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

function formatModified(timestamp?: number | null) {
  return timestamp == null ? "—" : new Date(timestamp * 1000).toLocaleString();
}

function FilesystemBrowser() {
  const [drives, setDrives] = useState<FilesystemLocation[]>([]);
  const [knownFolders, setKnownFolders] = useState<FilesystemLocation[]>([]);
  const [locationsLoading, setLocationsLoading] = useState(true);
  const [locationsError, setLocationsError] = useState<string>();
  const [currentPath, setCurrentPath] = useState<string>();
  const [listing, setListing] = useState<DirectoryListing>();
  const [directoryLoading, setDirectoryLoading] = useState(false);
  const [directoryError, setDirectoryError] = useState<string>();
  const [openingPath, setOpeningPath] = useState<string>();
  const [openError, setOpenError] = useState<string>();
  const [showHiddenSystem, setShowHiddenSystem] = useState(false);
  const [reloadToken, setReloadToken] = useState(0);
  const openingPathRef = useRef<string | undefined>(undefined);

  useEffect(() => {
    let active = true;
    setLocationsLoading(true);
    setLocationsError(undefined);

    const loadLocations = async () => {
      const [driveResult, folderResult] = await Promise.all([
        invoke<FilesystemLocation[]>("get_filesystem_roots").then(
          (value) => ({ value, error: undefined }),
          (cause: unknown) => ({ value: [] as FilesystemLocation[], error: String(cause) }),
        ),
        invoke<FilesystemLocation[]>("get_known_folders").then(
          (value) => ({ value, error: undefined }),
          (cause: unknown) => ({ value: [] as FilesystemLocation[], error: String(cause) }),
        ),
      ]);
      if (!active) return;
      setDrives(driveResult.value);
      setKnownFolders(folderResult.value);
      const errors = [driveResult.error, folderResult.error].filter(Boolean);
      if (errors.length > 0) setLocationsError(errors.join(" "));
      setLocationsLoading(false);
    };

    void loadLocations();
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    setOpenError(undefined);
    if (!currentPath) {
      setListing(undefined);
      setDirectoryError(undefined);
      setDirectoryLoading(false);
      return;
    }

    let active = true;
    setDirectoryLoading(true);
    setDirectoryError(undefined);
    setListing(undefined);
    void invoke<DirectoryListing>("list_directory", {
      path: currentPath,
      showHiddenSystem,
    })
      .then((value) => {
        if (active) setListing(value);
      })
      .catch((cause: unknown) => {
        if (active) setDirectoryError(String(cause));
      })
      .finally(() => {
        if (active) setDirectoryLoading(false);
      });

    return () => {
      active = false;
    };
  }, [currentPath, reloadToken, showHiddenSystem]);

  const openLocation = (location: FilesystemLocation) => {
    if (location.available && location.path) setCurrentPath(location.path);
  };

  const activateEntry = async (entry: DirectoryEntry) => {
    setOpenError(undefined);
    if (entry.isDirectory && !entry.isReparsePoint) {
      setCurrentPath(entry.path);
      return;
    }
    if (entry.isDirectory || entry.isReparsePoint || openingPathRef.current) return;

    openingPathRef.current = entry.path;
    setOpeningPath(entry.path);
    try {
      await invoke<void>("open_file", { path: entry.path });
    } catch (cause) {
      setOpenError(`Could not open "${entry.name}". ${String(cause)}`);
    } finally {
      openingPathRef.current = undefined;
      setOpeningPath(undefined);
    }
  };

  return (
    <section className="filesystem-browser" aria-label="Browse this PC">
      {currentPath ? (
        <>
          <div className="filesystem-toolbar">
            <button className="filesystem-back" type="button" onClick={() => setCurrentPath(undefined)}>
              Locations
            </button>
            <button
              className="filesystem-back"
              type="button"
              disabled={!listing?.parentPath || directoryLoading}
              onClick={() => {
                if (listing?.parentPath) setCurrentPath(listing.parentPath);
              }}
            >
              Up one level
            </button>
            <span className="filesystem-current-path">{listing?.path ?? currentPath}</span>
          </div>
          {listing && (
            <nav className="filesystem-breadcrumbs" aria-label="Location breadcrumbs">
              {listing.breadcrumbs.map((crumb, index) => (
                <span className="filesystem-breadcrumb" key={crumb.path}>
                  {index > 0 && <span aria-hidden="true">/</span>}
                  <button
                    type="button"
                    aria-current={index === listing.breadcrumbs.length - 1 ? "location" : undefined}
                    disabled={index === listing.breadcrumbs.length - 1 || directoryLoading}
                    onClick={() => setCurrentPath(crumb.path)}
                  >
                    {crumb.name}
                  </button>
                </span>
              ))}
            </nav>
          )}
          <div className="filesystem-options">
            <label className="filesystem-hidden-toggle">
              <input
                type="checkbox"
                checked={showHiddenSystem}
                onChange={(event) => setShowHiddenSystem(event.target.checked)}
              />
              Show hidden and system items
            </label>
          </div>
          <div className="filesystem-columns" aria-hidden="true">
            <span>Name</span>
            <span>Type</span>
            <span>Size</span>
            <span>Modified</span>
          </div>
          <div className="filesystem-content" aria-busy={directoryLoading}>
            {directoryLoading ? (
              <p className="filesystem-state" role="status">Loading folder contents…</p>
            ) : directoryError ? (
              <div className="filesystem-state filesystem-state--error" role="alert">
                <p>{directoryError}</p>
                <button type="button" onClick={() => setReloadToken((token) => token + 1)}>Try again</button>
              </div>
            ) : listing && (listing.entries.length > 0 || listing.issues.length > 0) ? (
              <>
                {openError && <p className="filesystem-warning" role="alert">{openError}</p>}
                {listing.issues.length > 0 && (
                  <p className="filesystem-warning" role="status">
                    Some entries could not be read. You can still browse the items that were accessible.
                  </p>
                )}
                {listing.entries.length > 0 ? (
                  <div className="filesystem-entries" role="list" aria-label="Folder contents">
                    {listing.entries.map((entry) => (
                      <div
                        className={`filesystem-entry${entry.isHidden ? " filesystem-entry--hidden" : ""}${entry.isSystem ? " filesystem-entry--system" : ""}`}
                        role="listitem"
                        key={entry.path}
                        onDoubleClick={() => void activateEntry(entry)}
                      >
                        <span className="filesystem-entry__name">
                          <span
                            className={`filesystem-entry__icon${entry.isDirectory ? " filesystem-entry__icon--folder" : ""}`}
                            aria-hidden="true"
                          >
                            <svg viewBox="0 0 20 18" fill="none">
                              {entry.isDirectory ? (
                                <path d="M1.5 4.5h6l1.8 2h9.2v9.7h-17V4.5Z" />
                              ) : (
                                <path d="M4 1.5h8l4 4v11H4v-15Z M12 1.5v4h4 M7 9h6 M7 12h6" />
                              )}
                            </svg>
                          </span>
                          {!entry.isReparsePoint ? (
                            <button
                              type="button"
                              className="filesystem-entry__open"
                              title={`Double-click to ${entry.isDirectory ? "open folder" : "open file"}`}
                              aria-label={`${entry.name}, double-click to ${entry.isDirectory ? "open folder" : "open file"}`}
                              aria-busy={openingPath === entry.path || undefined}
                              onClick={(event) => {
                                if (event.detail === 0) void activateEntry(entry);
                              }}
                            >
                              {entry.name}
                            </button>
                          ) : (
                            <span className="filesystem-entry__label">{entry.name}</span>
                          )}
                          {openingPath === entry.path && <small role="status">Opening…</small>}
                          {(entry.isHidden || entry.isSystem) && (
                            <small className="filesystem-entry__attribute">
                              {entry.isHidden && entry.isSystem
                                ? "Hidden · System"
                                : entry.isHidden
                                  ? "Hidden"
                                  : "System"}
                            </small>
                          )}
                          {entry.isReparsePoint && <small>Reparse point not followed</small>}
                        </span>
                        <span>{entry.isReparsePoint ? "Link" : entry.isDirectory ? "Folder" : entry.extension || "File"}</span>
                        <span>{formatSize(entry.size)}</span>
                        <span>{formatModified(entry.modifiedUnix)}</span>
                      </div>
                    ))}
                  </div>
                ) : (
                  <p className="filesystem-state">No accessible entries could be listed.</p>
                )}
                {listing.issues.length > 0 && (
                  <details className="filesystem-issues">
                    <summary>Show inaccessible entries ({listing.issues.length})</summary>
                    <ul>
                      {listing.issues.map((issue, index) => (
                        <li key={`${issue.path}-${index}`}><strong>{issue.path}</strong>: {issue.message}</li>
                      ))}
                    </ul>
                  </details>
                )}
              </>
            ) : listing ? (
              <p className="filesystem-state">This folder is empty.</p>
            ) : null}
          </div>
        </>
      ) : (
        <div className="filesystem-content filesystem-locations">
          <UniversalIndexPanel />
          {locationsLoading ? (
            <p className="filesystem-state" role="status">Checking available locations…</p>
          ) : (
            <>
              {locationsError && <p className="filesystem-warning" role="alert">{locationsError}</p>}
              <section className="filesystem-location-group" aria-labelledby="known-folders-title">
                <h2 id="known-folders-title">Quick access</h2>
                {knownFolders.length > 0 ? (
                  <div className="filesystem-location-grid">
                    {knownFolders.map((location) => (
                      <LocationButton key={location.id} location={location} onOpen={openLocation} />
                    ))}
                  </div>
                ) : (
                  <p className="filesystem-state">Known folders could not be resolved.</p>
                )}
              </section>
              <section className="filesystem-location-group" aria-labelledby="drives-title">
                <h2 id="drives-title">Drives</h2>
                {drives.length > 0 ? (
                  <div className="filesystem-location-grid">
                    {drives.map((location) => (
                      <LocationButton key={location.id} location={location} onOpen={openLocation} />
                    ))}
                  </div>
                ) : (
                  <p className="filesystem-state">
                    {locationsError ? "Drive information is unavailable." : "No available drives were reported by Windows."}
                  </p>
                )}
              </section>
            </>
          )}
        </div>
      )}
    </section>
  );
}

function LocationButton({
  location,
  onOpen,
}: {
  location: FilesystemLocation;
  onOpen: (location: FilesystemLocation) => void;
}) {
  return (
    <button
      className="filesystem-location"
      type="button"
      disabled={!location.available || !location.path}
      title={location.error ?? location.path ?? location.name}
      onClick={() => onOpen(location)}
    >
      <span className="filesystem-entry__icon filesystem-entry__icon--folder" aria-hidden="true">
        <svg viewBox="0 0 20 18" fill="none">
          <path d="M1.5 4.5h6l1.8 2h9.2v9.7h-17V4.5Z" />
        </svg>
      </span>
      <span className="filesystem-location__text">
        <strong>{location.name}</strong>
        <small>{location.path ?? location.error ?? location.locationType}</small>
        {!location.available && location.error && <small className="filesystem-location__error">{location.error}</small>}
      </span>
      <span className="filesystem-location__kind">{location.locationType.replace("-", " ")}</span>
    </button>
  );
}

export default FilesystemBrowser;
