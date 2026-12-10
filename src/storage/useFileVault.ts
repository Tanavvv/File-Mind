import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { tryAcquireEjectConfirmation } from "./ejectConfirmationGate";

export type VaultCandidate = {
  volumeId: string; serial: number; deviceSerial: string | null; label: string; mountPath: string;
  totalBytes: number; freeBytes: number;
};
export type VaultSnapshot = {
  registered: boolean; connected: boolean; status: string; label?: string;
  mountPath?: string; indexedFiles: number; totalBytes: number; freeBytes: number;
  error?: string; candidates: VaultCandidate[];
};
export type SearchResult = {
  relativePath: string; name: string; extension: string; size: number; modifiedUnix?: number;
};
export type ScanIssue = { relativePath: string; kind: string; reason: string };
export type ScanSummary = {
  filesDiscovered: number;
  indexedFiles: number;
  filesSkipped: number;
  skippedDirectories: number;
  failedFiles: number;
  failedEntries: number;
  directoriesVisited: number;
  status: "complete" | "partial" | "cancelled" | "failed";
  issues: ScanIssue[];
};
export type ScanProgress = {
  filesDiscovered: number;
  filesIndexed: number;
  directoriesVisited: number;
  currentPath: string;
};
export type EjectWorkflowSnapshot = {
  phase: "idle" | "preparing" | "prepared" | "ejecting";
  requestId?: string;
  progress?: string;
  error?: string;
  attemptNumber: number;
};

const empty: VaultSnapshot = { registered: false, connected: false, status: "unavailable", indexedFiles: 0, totalBytes: 0, freeBytes: 0, candidates: [] };
const idleEjectWorkflow: EjectWorkflowSnapshot = { phase: "idle", attemptNumber: 0 };

function logEjectDiagnostic(requestId: string, event: string, details: Record<string, unknown> = {}) {
  console.info("FILEMIND_EJECT_DIAGNOSTIC", {
    timestampUnixMs: Date.now(),
    requestId,
    event,
    ...details,
  });
}

export function useFileVault() {
  const [snapshot, setSnapshot] = useState<VaultSnapshot>(empty);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [scanning, setScanning] = useState(false);
  const [scanProgress, setScanProgress] = useState<ScanProgress>();
  const [ejectWorkflow, setEjectWorkflow] = useState(idleEjectWorkflow);
  const [ejectWorkflowLoaded, setEjectWorkflowLoaded] = useState(false);
  const [ejectCancelling, setEjectCancelling] = useState(false);
  const ejectWorkflowRef = useRef(idleEjectWorkflow);
  const ejectConfirmationInFlight = useRef(false);
  const updateEjectWorkflow = useCallback((value: EjectWorkflowSnapshot) => {
    ejectWorkflowRef.current = value;
    setEjectWorkflow(value);
  }, []);

  const refresh = useCallback(async () => {
    if (ejectWorkflowRef.current.phase === "ejecting") return undefined;
    try {
      const value = await invoke<VaultSnapshot>("get_vault_snapshot");
      setSnapshot(value);
      if (value.error) setError(value.error);
      else setError(undefined);
      return value;
    } catch (cause) {
      if (ejectWorkflowRef.current.phase !== "idle") return undefined;
      setSnapshot((current) => current.status === "unavailable" ? current : { ...current, connected: false, status: "unavailable" });
      setError(String(cause));
      return undefined;
    }
  }, []);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void listen<EjectWorkflowSnapshot>("file-vault-eject-progress", (event) => {
      if (!active) return;
      const currentRequestId = ejectWorkflowRef.current.requestId;
      if (currentRequestId && event.payload.requestId !== currentRequestId) return;
      updateEjectWorkflow(event.payload);
    }).then((stop) => {
      if (active) unlisten = stop;
      else stop();
    }).catch((cause) => {
      console.error("Could not listen for File Vault eject progress:", cause);
    });
    void invoke<EjectWorkflowSnapshot>("get_file_vault_eject_state")
      .then((workflow) => {
        if (active) {
          updateEjectWorkflow(workflow);
          setEjectWorkflowLoaded(true);
        }
      })
      .catch((cause) => {
        if (active) setError(`Could not read File Vault eject state: ${String(cause)}`);
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [updateEjectWorkflow]);

  useEffect(() => {
    if (!ejectWorkflowLoaded || ejectWorkflow.phase !== "idle") return;
    void refresh();
    const timer = window.setInterval(() => void refresh(), 5000);
    return () => window.clearInterval(timer);
  }, [ejectWorkflow.phase, ejectWorkflowLoaded, refresh]);

  useEffect(() => {
    if (!scanning) return;
    let active = true;
    let polling = false;
    const poll = async () => {
      if (polling) return;
      polling = true;
      try {
        const progress = await invoke<ScanProgress | null>("get_file_vault_scan_progress");
        if (active) setScanProgress(progress ?? undefined);
      } catch (cause) {
        if (active) setError(`Could not read File Vault scan progress: ${String(cause)}`);
      } finally {
        polling = false;
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 500);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [scanning]);

  const run = useCallback(async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
    setBusy(true); setError(undefined);
    try { const result = await invoke<T>(command, args); await refresh(); return result; }
    catch (cause) { setError(String(cause)); throw cause; }
    finally { setBusy(false); }
  }, [refresh]);

  const scan = useCallback(async () => {
    setScanning(true);
    setScanProgress(undefined);
    try { return await run<ScanSummary>("scan_file_vault"); }
    catch (cause) {
      await refresh();
      setError(String(cause));
      throw cause;
    }
    finally { setScanning(false); setScanProgress(undefined); }
  }, [run]);

  const cancelScan = useCallback(async () => {
    try { await invoke("cancel_file_vault_scan"); }
    catch (cause) { setError(String(cause)); throw cause; }
  }, []);

  const prepareEject = useCallback(async () => {
    if (ejectWorkflowRef.current.phase !== "idle") {
      throw new Error("A File Vault eject workflow is already active.");
    }
    const requestId = globalThis.crypto.randomUUID();
    logEjectDiagnostic(requestId, "frontend_preparation_begin", {
      connected: snapshot.connected,
      status: snapshot.status,
      mountPath: snapshot.mountPath ?? null,
    });
    updateEjectWorkflow({
      phase: "preparing",
      requestId,
      progress: "Stopping active operations…",
      attemptNumber: 0,
    });
    setError(undefined);
    try {
      const prepared = await invoke<EjectWorkflowSnapshot>("prepare_file_vault_eject", { requestId });
      updateEjectWorkflow(prepared);
      logEjectDiagnostic(requestId, "frontend_preparation_complete", { phase: prepared.phase });
    } catch (cause) {
      let backendWorkflow: EjectWorkflowSnapshot | undefined;
      try {
        backendWorkflow = await invoke<EjectWorkflowSnapshot>("get_file_vault_eject_state");
      } catch (stateCause) {
        backendWorkflow = undefined;
        console.error("Could not read File Vault eject state after preparation failed:", stateCause);
      }
      const workflow = backendWorkflow ?? idleEjectWorkflow;
      updateEjectWorkflow(workflow);
      if (workflow.phase === "idle") {
        await refresh();
        setError(String(cause));
      }
      logEjectDiagnostic(requestId, "frontend_preparation_failed", {
        phase: workflow.phase,
        error: String(cause),
      });
      throw cause;
    } finally {
      setEjectWorkflowLoaded(true);
    }
  }, [refresh, snapshot.connected, snapshot.mountPath, snapshot.status, updateEjectWorkflow]);

  const confirmEject = useCallback(async () => {
    const current = ejectWorkflowRef.current;
    if (!tryAcquireEjectConfirmation(current.phase, ejectConfirmationInFlight)) {
      if (ejectConfirmationInFlight.current) return;
      throw new Error("File Vault is not ready for eject confirmation.");
    }
    if (!current.requestId) {
      ejectConfirmationInFlight.current = false;
      throw new Error("File Vault is not ready for eject confirmation.");
    }
    const { requestId } = current;
    try {
      updateEjectWorkflow({
        ...current,
        phase: "ejecting",
        progress: "Revalidating File Vault identity…",
        error: undefined,
      });
      logEjectDiagnostic(requestId, "frontend_confirmation_accepted", {
        attemptNumber: current.attemptNumber + 1,
      });
      await invoke<void>("confirm_file_vault_eject", { requestId });
      updateEjectWorkflow(idleEjectWorkflow);
      const finalSnapshot = await refresh();
      logEjectDiagnostic(requestId, "frontend_connection_state_final", {
        connected: finalSnapshot?.connected ?? null,
        status: finalSnapshot?.status ?? "unavailable",
        mountPath: finalSnapshot?.mountPath ?? null,
      });
    } catch (cause) {
      let backendWorkflow: EjectWorkflowSnapshot | undefined;
      try {
        backendWorkflow = await invoke<EjectWorkflowSnapshot>("get_file_vault_eject_state");
      } catch (stateCause) {
        backendWorkflow = undefined;
        console.error("Could not read File Vault eject state after confirmation failed:", stateCause);
      }
      const workflow = backendWorkflow ?? {
        ...current,
        phase: "prepared" as const,
        error: String(cause),
      };
      updateEjectWorkflow({
        ...workflow,
        error: workflow.error ?? String(cause),
      });
      if (workflow.phase !== "ejecting") await refresh();
      logEjectDiagnostic(requestId, "frontend_eject_failed", {
        phase: workflow.phase,
        attemptNumber: current.attemptNumber + 1,
        error: String(cause),
      });
    } finally {
      ejectConfirmationInFlight.current = false;
    }
  }, [refresh, updateEjectWorkflow]);

  const cancelEject = useCallback(async () => {
    const current = ejectWorkflowRef.current;
    if (current.phase !== "prepared" || !current.requestId) {
      throw new Error("File Vault is not waiting for confirmation.");
    }
    const { requestId } = current;
    setEjectCancelling(true);
    try {
      await invoke<void>("cancel_file_vault_eject", { requestId });
      updateEjectWorkflow(idleEjectWorkflow);
      logEjectDiagnostic(requestId, "frontend_confirmation_cancelled");
      await refresh();
    } catch (cause) {
      updateEjectWorkflow({ ...current, error: String(cause) });
      setError(String(cause));
      throw cause;
    } finally {
      setEjectCancelling(false);
    }
  }, [refresh, updateEjectWorkflow]);

  return {
    snapshot, busy, error, refresh, scanning, scanProgress, ejectWorkflow,
    ejectWorkflowLoaded, ejectCancelling,
    register: (candidate: VaultCandidate) => run<VaultSnapshot>("register_file_vault", { volumeId: candidate.volumeId, serial: candidate.serial, deviceSerial: candidate.deviceSerial }),
    scan,
    cancelScan,
    prepareEject,
    confirmEject,
    cancelEject,
    search: (query: string) => run<SearchResult[]>("search_file_vault", { query, limit: 100 }),
  };
}
