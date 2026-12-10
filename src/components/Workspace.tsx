import FileBrowser from "./FileBrowser";
import WorkspaceHeader from "./WorkspaceHeader";
import HomeExperience from "./HomeExperience";
import type { DestinationId } from "./NavigationDrawer";
import FileVaultPanel from "./FileVaultPanel";
import type {
  EjectWorkflowSnapshot,
  ScanProgress,
  ScanSummary,
  SearchResult,
  VaultSnapshot,
} from "../storage/useFileVault";

const destinationTitles: Record<DestinationId, string> = {
  home: "Home",
  files: "Files",
  recent: "Recent",
  starred: "Starred",
  duplicates: "Duplicate Review",
  photos: "Photo Review",
  deleted: "Recently Deleted",
  "file-vault": "File Vault",
  "this-pc": "This PC",
  settings: "Settings",
};

const destinationStates: Record<Exclude<DestinationId, "home" | "files">, { title: string; detail: string }> = {
  recent: { title: "Recent activity unavailable", detail: "Local file activity tracking has not been implemented." },
  starred: { title: "Starred files unavailable", detail: "Starred file support has not been implemented." },
  duplicates: { title: "Duplicate review unavailable", detail: "Duplicate detection has not been implemented." },
  photos: { title: "Photo review unavailable", detail: "Photo review has not been implemented." },
  deleted: { title: "File recovery unavailable", detail: "Recently deleted file recovery has not been implemented." },
  "file-vault": { title: "File Vault unavailable", detail: "Drive detection has not been implemented." },
  "this-pc": { title: "Local browsing unavailable", detail: "This PC file browsing has not been implemented." },
  settings: { title: "Settings unavailable", detail: "Settings are not available in this build." },
};

function Workspace({
  destination,
  homeRevealed,
  onHomeStartupComplete,
  vault,
  vaultBusy,
  vaultEjectWorkflow,
  vaultEjectWorkflowLoaded,
  vaultError,
  vaultScanning,
  vaultScanProgress,
  onPrepareEjectVault,
  onRegisterVault,
  onScanVault,
  onCancelVaultScan,
  onRefreshVault,
  onSearchVault,
}: {
  destination: DestinationId;
  homeRevealed: boolean;
  onHomeStartupComplete: () => void;
  vault: VaultSnapshot;
  vaultBusy: boolean;
  vaultEjectWorkflow: EjectWorkflowSnapshot;
  vaultEjectWorkflowLoaded: boolean;
  vaultError?: string;
  vaultScanning: boolean;
  vaultScanProgress?: ScanProgress;
  onPrepareEjectVault: () => Promise<void>;
  onRegisterVault: (candidate: VaultSnapshot["candidates"][number]) => Promise<unknown>;
  onScanVault: () => Promise<ScanSummary>;
  onCancelVaultScan: () => Promise<void>;
  onRefreshVault: () => Promise<void>;
  onSearchVault: (query: string) => Promise<SearchResult[]>;
}) {
  const previewActiveLayout = import.meta.env.DEV
    && new URLSearchParams(window.location.search).get("workspace") === "active";
  const homeVisible = destination === "home";

  return (
    <main id="workspace" className={`workspace workspace--${destination}`}>
      <HomeExperience
        layout={previewActiveLayout ? "active" : "idle"}
        visible={homeVisible}
        homeRevealed={homeRevealed}
        vault={vault}
        vaultEjectWorkflow={vaultEjectWorkflow}
        vaultEjectWorkflowLoaded={vaultEjectWorkflowLoaded}
        vaultError={vaultError}
        onPrepareEjectVault={onPrepareEjectVault}
        onOrbStartupComplete={onHomeStartupComplete}
      />
      {!homeVisible && (
        <>
          <WorkspaceHeader title={destinationTitles[destination]} />
          {destination === "files" ? (
            <FileBrowser vault={vault} onSearch={onSearchVault} />
          ) : destination === "file-vault" ? (
            <FileVaultPanel snapshot={vault} busy={vaultBusy} scanning={vaultScanning} progress={vaultScanProgress} error={vaultError} onRegister={onRegisterVault} onScan={onScanVault} onCancelScan={onCancelVaultScan} onRefresh={onRefreshVault} />
          ) : (
            <section className="destination-empty" aria-live="polite">
              <p className="eyebrow">UNAVAILABLE</p>
              <h2>{destinationStates[destination].title}</h2>
              <p>{destinationStates[destination].detail}</p>
            </section>
          )}
        </>
      )}
    </main>
  );
}

export default Workspace;
