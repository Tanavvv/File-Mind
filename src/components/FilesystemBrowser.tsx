import { useEffect, useState } from "react";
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
  const [reloadToken, setReloadToken] = useState(0);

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
    void invoke<DirectoryListing>("list_directory", { path: currentPath })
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
  }, [currentPath, reloadToken]);

  const openLocation = (location: FilesystemLocation) => {
    if (location.available && location.path) setCurrentPath(location.path);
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
                {listing.issues.length > 0 && (
                  <p className="filesystem-warning" role="status">
                    Some entries could not be read. You can still browse the items that were accessible.
                  </p>
                )}
                {listing.entries.length > 0 ? (
                  <div className="filesystem-entries" role="list" aria-label="Folder contents">
                    {listing.entries.map((entry) => (
                      <div className="filesystem-entry" role="listitem" key={entry.path}>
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
                          {entry.isDirectory && !entry.isReparsePoint ? (
                            <button
                              type="button"
                              className="filesystem-entry__open"
                              onClick={() => setCurrentPath(entry.path)}
                            >
                              {entry.name}
                            </button>
                          ) : (
                            <span className="filesystem-entry__label">{entry.name}</span>
                          )}
                          {entry.isReparsePoint && <small>Link not followed</small>}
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
