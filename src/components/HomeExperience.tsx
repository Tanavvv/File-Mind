import AssistantComposer from "./AssistantComposer";
import OrbMount from "./OrbMount";
import type { EjectWorkflowSnapshot, VaultSnapshot } from "../storage/useFileVault";

type HomeExperienceProps = {
  layout: "idle" | "active";
  visible: boolean;
  homeRevealed: boolean;
  vault: VaultSnapshot;
  vaultEjectWorkflow: EjectWorkflowSnapshot;
  vaultEjectWorkflowLoaded: boolean;
  vaultError?: string;
  onPrepareEjectVault: () => Promise<void>;
  onOrbStartupComplete: () => void;
};

function HomeExperience({
  layout,
  visible,
  homeRevealed,
  vault,
  vaultEjectWorkflow,
  vaultEjectWorkflowLoaded,
  vaultError,
  onPrepareEjectVault,
  onOrbStartupComplete,
}: HomeExperienceProps) {
  const stageLayout = homeRevealed ? layout : "startup";
  const vaultState = vault.connected
    ? `Connected · ${vault.label || vault.mountPath || "File Vault"}`
    : vault.status === "identity-mismatch"
      ? "Drive identity mismatch"
      : vault.status === "unavailable"
        ? "Connection status unavailable"
        : vault.registered
          ? "Registered drive disconnected"
          : "No drive registered";

  return (
    <section
      className={`home-stage home-stage--${stageLayout}${visible ? "" : " home-stage--suspended"}`}
      aria-label="Filemind home"
      aria-hidden={!visible}
      hidden={!visible}
    >
      <aside className="home-vault" aria-label="File Vault connection">
        <div className={`home-vault__heading${vault.connected ? " home-vault__heading--connected" : ""}`}>
          <span className="status-mark" aria-hidden="true" />
          <span>FILE VAULT</span>
        </div>
        <p className="home-vault__state">{vaultState}</p>
        {vault.connected && (
          <p className="home-vault__detail">{vault.indexedFiles.toLocaleString()} file names indexed</p>
        )}
        {vault.connected && (
          <button
            id="file-vault-eject"
            className="home-vault__eject"
            type="button"
            disabled={!vaultEjectWorkflowLoaded || vaultEjectWorkflow.phase !== "idle"}
            onClick={() => void onPrepareEjectVault().catch(() => undefined)}
          >
            {!vaultEjectWorkflowLoaded
              ? "Checking File Vault…"
              : vaultEjectWorkflow.phase === "preparing"
                ? "Preparing…"
                : "Eject File Vault"}
          </button>
        )}
        {vaultError && <p className="home-vault__error" role="status">{vaultError}</p>}
      </aside>
      <OrbMount
        layout={layout}
        homeRevealed={homeRevealed}
        vaultConnected={vault.status === "unavailable" ? undefined : vault.connected}
        onStartupComplete={onOrbStartupComplete}
      />
      {layout === "active" && (
        <div className="home-stage__empty" role="status">No conversation is active.</div>
      )}
      <AssistantComposer />
    </section>
  );
}

export default HomeExperience;
