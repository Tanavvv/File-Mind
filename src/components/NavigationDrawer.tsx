import { useLayoutEffect, useRef } from "react";
import type { VaultSnapshot } from "../storage/useFileVault";

export type DestinationId =
  | "home"
  | "files"
  | "recent"
  | "starred"
  | "duplicates"
  | "photos"
  | "deleted"
  | "file-vault"
  | "this-pc"
  | "settings";

type NavigationDrawerProps = {
  isOpen: boolean;
  destination: DestinationId;
  onClose: () => void;
  onNavigate: (destination: DestinationId) => void;
  vault: VaultSnapshot;
};

const navigationGroups: { title: string; items: { id: DestinationId; label: string }[] }[] = [
  { title: "MAIN", items: [
    { id: "home", label: "Home" },
    { id: "files", label: "Files" },
    { id: "recent", label: "Recent" },
    { id: "starred", label: "Starred" },
  ] },
  { title: "TOOLS", items: [
    { id: "duplicates", label: "Duplicate Review" },
    { id: "photos", label: "Photo Review" },
    { id: "deleted", label: "Recently Deleted" },
  ] },
  { title: "STORAGE", items: [
    { id: "file-vault", label: "File Vault" },
    { id: "this-pc", label: "This PC" },
  ] },
];

function NavigationDrawer({ isOpen, destination, onClose, onNavigate, vault }: NavigationDrawerProps) {
  const drawerRef = useRef<HTMLElement>(null);
  const navigationRef = useRef<HTMLElement>(null);

  useLayoutEffect(() => {
    const drawer = drawerRef.current;
    const navigation = navigationRef.current;
    if (!drawer || !navigation) return;

    const updateIndicator = () => {
      const activeItem = drawer.querySelector<HTMLElement>('[aria-current="page"]');
      if (!activeItem) {
        drawer.style.setProperty("--active-nav-opacity", "0");
        return;
      }

      const drawerTop = drawer.getBoundingClientRect().top;
      const activeRect = activeItem.getBoundingClientRect();
      drawer.style.setProperty("--active-nav-top", `${activeRect.top - drawerTop}px`);
      drawer.style.setProperty("--active-nav-height", `${activeRect.height}px`);
      drawer.style.setProperty("--active-nav-opacity", "1");
    };

    updateIndicator();
    const observer = new ResizeObserver(updateIndicator);
    observer.observe(drawer);
    observer.observe(navigation);
    navigation.addEventListener("scroll", updateIndicator);
    return () => {
      observer.disconnect();
      navigation.removeEventListener("scroll", updateIndicator);
    };
  }, [destination]);

  return (
    <>
      <div
        className={`drawer-scrim${isOpen ? " drawer-scrim--visible" : ""}`}
        aria-hidden={!isOpen}
        onClick={onClose}
      />
      <aside
        ref={drawerRef}
        id="navigation-drawer"
        className={`navigation-drawer${isOpen ? " navigation-drawer--open" : ""}`}
        aria-label="Main navigation"
        aria-hidden={!isOpen}
      >
        <div className="drawer-topline">
          <p className="eyebrow"><span>01</span> / NAVIGATION</p>
        </div>
        <nav ref={navigationRef} className="drawer-nav" aria-label="Destinations">
          {navigationGroups.map((group) => (
            <section className="drawer-group" key={group.title}>
              <p className="eyebrow">{group.title}</p>
              {group.items.map((item) => (
                <button
                  className={`drawer-link${destination === item.id ? " drawer-link--active" : ""}`}
                  type="button"
                  key={item.id}
                  aria-current={destination === item.id ? "page" : undefined}
                  onClick={() => onNavigate(item.id)}
                >
                  <span>{item.label}</span>
                </button>
              ))}
            </section>
          ))}
        </nav>
        <section className="drawer-storage" aria-labelledby="drawer-storage-title">
          <p className="eyebrow">STORAGE</p>
          <div className={`storage-heading${vault.connected ? " storage-heading--connected" : ""}`}>
            <span className="status-mark" aria-hidden="true" />
            <h2 id="drawer-storage-title">File Vault</h2>
          </div>
          <p className="storage-state">{vault.connected ? `Connected · ${vault.label || vault.mountPath}` : vault.status === "identity-mismatch" ? "Drive identity mismatch" : vault.registered ? "Registered drive disconnected" : vault.status === "unavailable" ? "Drive detection unavailable" : "No drive registered"}</p>
          <p className="storage-note">{vault.connected ? `${vault.indexedFiles.toLocaleString()} file names indexed.` : vault.registered ? "Reconnect the registered volume to access its local catalog." : "Connect an external drive and register it in File Vault."}</p>
        </section>
        <div className="drawer-footer">
          <button
            className={`settings-link${destination === "settings" ? " drawer-link--active" : ""}`}
            type="button"
            aria-current={destination === "settings" ? "page" : undefined}
            onClick={() => onNavigate("settings")}
          >
            Settings
          </button>
          <span>FILEMIND</span>
        </div>
      </aside>
    </>
  );
}

export default NavigationDrawer;
