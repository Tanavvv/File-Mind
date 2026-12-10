import { useEffect, useRef, useState } from "react";
import NavigationDrawer from "./components/NavigationDrawer";
import Workspace from "./components/Workspace";
import FileVaultEjectDialog from "./components/FileVaultEjectDialog";
import type { DestinationId } from "./components/NavigationDrawer";
import { useFileVault } from "./storage/useFileVault";
import "./App.css";

function App() {
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [destination, setDestination] = useState<DestinationId>("home");
  const [homeRevealed, setHomeRevealed] = useState(false);
  const vault = useFileVault();
  const ejectWorkflowActive = vault.ejectWorkflow.phase !== "idle";
  const homeRevealReported = useRef(false);
  const menuButtonRef = useRef<HTMLButtonElement>(null);

  const revealHome = () => {
    if (homeRevealReported.current) return;
    homeRevealReported.current = true;
    setHomeRevealed(true);
  };

  useEffect(() => {
    if (!drawerOpen) return;

    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setDrawerOpen(false);
        menuButtonRef.current?.focus();
      }
    };

    window.addEventListener("keydown", closeOnEscape);
    return () => window.removeEventListener("keydown", closeOnEscape);
  }, [drawerOpen]);

  const closeDrawer = () => {
    setDrawerOpen(false);
    menuButtonRef.current?.focus();
  };

  return (
    <div className={`filemind-app${homeRevealed ? "" : " filemind-app--starting"}`}>
      <div className="filemind-shell" inert={ejectWorkflowActive}>
        <button
          ref={menuButtonRef}
          className={`menu-toggle${drawerOpen ? " menu-toggle--open" : ""}`}
          type="button"
          aria-label={drawerOpen ? "Close navigation" : "Open navigation"}
          aria-expanded={drawerOpen}
          aria-controls="navigation-drawer"
          disabled={ejectWorkflowActive}
          onClick={() => setDrawerOpen((open) => !open)}
        >
          <span />
          <span />
          <span />
        </button>
        <header className="app-header">
          <button
            className="brand"
            type="button"
            disabled={ejectWorkflowActive}
            onClick={() => setDestination("home")}
            aria-label="Filemind Home"
          >
            <span className="brand-mark" aria-hidden="true">
              <svg viewBox="0 0 28 28" fill="none">
                <path d="M14 2.5 24 8.25v11.5L14 25.5 4 19.75V8.25L14 2.5Z" />
                <path d="M14 2.5v23M4 8.25l20 11.5M24 8.25l-20 11.5M14 2.5l10 5.75M14 2.5 4 8.25" />
              </svg>
            </span>
            <span className="brand-name">filemind</span>
          </button>
          <div className="header-meta" aria-label="Private workspace">
            <span>LOCAL WORKSPACE</span>
          </div>
        </header>
        <Workspace
          destination={destination}
          homeRevealed={homeRevealed}
          onHomeStartupComplete={revealHome}
          vault={vault.snapshot}
          vaultBusy={vault.busy}
          vaultEjectWorkflow={vault.ejectWorkflow}
          vaultEjectWorkflowLoaded={vault.ejectWorkflowLoaded}
          vaultError={vault.error}
          vaultScanning={vault.scanning}
          vaultScanProgress={vault.scanProgress}
          onPrepareEjectVault={vault.prepareEject}
          onRegisterVault={vault.register}
          onScanVault={vault.scan}
          onCancelVaultScan={vault.cancelScan}
          onRefreshVault={() => vault.refresh().then(() => undefined)}
          onSearchVault={vault.search}
        />
        <NavigationDrawer
          isOpen={drawerOpen}
          destination={destination}
          onClose={closeDrawer}
          onNavigate={(next) => {
            if (!ejectWorkflowActive) setDestination(next);
          }}
          vault={vault.snapshot}
        />
      </div>
      <FileVaultEjectDialog
        workflow={vault.ejectWorkflow}
        cancelling={vault.ejectCancelling}
        onConfirm={vault.confirmEject}
        onCancel={vault.cancelEject}
      />
    </div>
  );
}

export default App;
