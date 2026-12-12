import { useEffect, useRef } from "react";
import type { KeyboardEvent } from "react";
import type { EjectWorkflowSnapshot } from "../storage/useFileVault";

type FileVaultEjectDialogProps = {
  workflow: EjectWorkflowSnapshot;
  cancelling: boolean;
  onConfirm: () => Promise<void>;
  onCancel: () => Promise<void>;
};

function FileVaultEjectDialog({
  workflow,
  cancelling,
  onConfirm,
  onCancel,
}: FileVaultEjectDialogProps) {
  const dialogRef = useRef<HTMLElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const isOpen = workflow.phase !== "idle";

  useEffect(() => {
    if (!isOpen) return;
    previousFocusRef.current = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    dialogRef.current?.focus();
    return () => {
      const previous = previousFocusRef.current;
      window.requestAnimationFrame(() => {
        if (previous?.isConnected && !previous.hasAttribute("disabled")) {
          previous.focus();
        } else {
          const fallback = document.getElementById("file-vault-eject")
            ?? document.querySelector<HTMLButtonElement>(".menu-toggle");
          fallback?.focus();
        }
      });
    };
  }, [isOpen]);

  useEffect(() => {
    if (!isOpen || workflow.phase === "preparing" || workflow.phase === "ejecting") return;
    const firstAction = dialogRef.current?.querySelector<HTMLButtonElement>("button:not(:disabled)");
    firstAction?.focus();
  }, [isOpen, workflow.phase, workflow.error]);

  if (!isOpen) return null;

  const handleKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (workflow.phase === "prepared" && !cancelling) void onCancel().catch(() => undefined);
      return;
    }
    if (event.key !== "Tab") return;
    const actions = Array.from(
      dialogRef.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [],
    );
    if (actions.length === 0) {
      event.preventDefault();
      dialogRef.current?.focus();
      return;
    }
    const first = actions[0];
    const last = actions[actions.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  const preparing = workflow.phase === "preparing";
  const ejecting = workflow.phase === "ejecting";
  const failed = workflow.phase === "prepared" && Boolean(workflow.error);

  return (
    <div className="file-vault-eject-scrim">
      <section
        ref={dialogRef}
        className="file-vault-eject-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="file-vault-eject-title"
        aria-describedby="file-vault-eject-description"
        tabIndex={-1}
        onKeyDown={handleKeyDown}
      >
        <div className="file-vault-eject-dialog__heading">
          <span className={`file-vault-eject-dialog__symbol${failed ? " file-vault-eject-dialog__symbol--warning" : ""}`} aria-hidden="true">
            <svg viewBox="0 0 24 24" fill="none">
              <path d="M7 3.5h10v6H7zM9 9.5v4.2l3 2.2 3-2.2V9.5M12 15.9v4.6M9 20.5h6" />
            </svg>
          </span>
          <div>
            <p className="eyebrow">FILE VAULT / SAFE REMOVAL</p>
            <span className={`file-vault-eject-dialog__state${failed ? " file-vault-eject-dialog__state--warning" : ""}`}>
              {preparing ? "Preparing" : ejecting ? "In progress" : failed ? "Action needed" : "Ready"}
            </span>
          </div>
        </div>
        <h2 id="file-vault-eject-title">
          {preparing
            ? "Preparing File Vault…"
            : ejecting
              ? "Ejecting File Vault…"
              : failed
                ? "File Vault is still connected"
                : "File Vault is ready"}
        </h2>
        {preparing || ejecting ? (
          <p id="file-vault-eject-description" className="file-vault-eject-dialog__progress" role="status" aria-live="polite">
            {workflow.progress ?? (preparing ? "Stopping active operations…" : "Revalidating File Vault identity…")}
          </p>
        ) : failed ? (
          <p id="file-vault-eject-description" className="file-vault-eject-dialog__error" role="alert">
            {workflow.error}
            <span>Windows kept the drive connected. Try Again to make another request, or Cancel to return to File Vault.</span>
          </p>
        ) : (
          <p id="file-vault-eject-description">
            Filemind has finished its operations and released its access. Confirm to request safe removal from Windows.
          </p>
        )}
        {workflow.phase === "prepared" && (
          <div className="file-vault-eject-dialog__actions">
            <button
              className="file-vault-eject-dialog__secondary"
              type="button"
              disabled={cancelling}
              onClick={() => void onCancel().catch(() => undefined)}
            >
              {cancelling ? "Restoring Filemind…" : "Cancel"}
            </button>
            {failed ? (
              <button
                className="file-vault-eject-dialog__primary"
                type="button"
                disabled={cancelling}
                onClick={() => void onConfirm().catch(() => undefined)}
              >
                Try Again
              </button>
            ) : (
              <button
                className="file-vault-eject-dialog__primary"
                type="button"
                disabled={cancelling}
                onClick={() => void onConfirm().catch(() => undefined)}
              >
                Eject File Vault
              </button>
            )}
          </div>
        )}
      </section>
    </div>
  );
}

export default FileVaultEjectDialog;
