import { decodePasteBytes, type KeyEvent } from "@opentui/core";
import { useKeyboard, usePaste, useTerminalDimensions } from "@opentui/react";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Header } from "./components/header";
import { KeyHints } from "./components/keymap";
import { ForgetRigDialog, HelpOverlay, QuitPendingDialog, SizeGate } from "./components/modal";
import { Nav } from "./components/nav";
import { StatusBar } from "./components/status-bar";
import { UpdateBanner } from "./components/update-banner";
import type { ResolvedConfig } from "./lib/config";
import {
  createMiningRuntime,
  initialMiningView,
  type MiningRuntime,
  type MiningView,
} from "./lib/mining";
import { PayoutsClient, PayoutsController, type PayoutsView } from "./lib/payouts";
import {
  RIG_ID_MAX_LENGTH,
  type RigErrorInfo,
  type RigManager,
  type RigView,
  rigErrorInfo,
} from "./lib/rig";
import { cyclePage, type PageId, pageForNumber } from "./lib/store/routing";
import { checkForUpdate, resolveManifestUrl, UpdateError, type UpdateUiState } from "./lib/update";
import { MINER_VERSION } from "./lib/version";
import { AnnPage } from "./pages/ann";
import { DashboardPage } from "./pages/dashboard";
import { MiningPage } from "./pages/mining";
import { PayoutsPage } from "./pages/payouts";
import { RigPromptPage } from "./pages/rig";
import { SettingsPage } from "./pages/settings";
import { createTheme } from "./theme";

const MIN_WIDTH = 80;
const MIN_HEIGHT = 24;
const MAX_FRAME_WIDTH = 120;
const LEADER_TIMEOUT_MS = 750;

const LEADER_PAGES: Record<string, PageId> = {
  d: "dashboard",
  m: "mining",
  a: "ann",
  p: "payouts",
  s: "settings",
};

const EMPTY_PAYOUTS_VIEW: PayoutsView = {
  data: null,
  error: null,
  loading: false,
  updatedAt: null,
};

export interface AppProps {
  config: ResolvedConfig;
  manager: RigManager;
  initialView: RigView;
  installPath: string | null;
  onQuit: () => void;
}

export function App({ config, manager, initialView, installPath, onQuit }: AppProps) {
  const { width, height } = useTerminalDimensions();
  const theme = useMemo(
    () => createTheme(config.theme, config.ascii),
    [config.theme, config.ascii],
  );

  const [page, setPage] = useState<PageId>("dashboard");
  const [view, setView] = useState<RigView>(initialView);
  const [editingRig, setEditingRig] = useState(initialView.status === "missing");
  const [rigInput, setRigInput] = useState("");
  const [rigError, setRigError] = useState<RigErrorInfo | null>(null);
  const [savingRig, setSavingRig] = useState(false);
  const [showHelp, setShowHelp] = useState(false);
  const [confirmForgetRig, setConfirmForgetRig] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [updateState, setUpdateState] = useState<UpdateUiState>({ kind: "idle" });
  const [miningView, setMiningView] = useState<MiningView | null>(null);
  const [confirmQuit, setConfirmQuit] = useState(false);
  const [payoutsView, setPayoutsView] = useState<PayoutsView | null>(null);
  const [leader, setLeader] = useState<"g" | null>(null);
  const savingRigRef = useRef(false);
  const updateCheckRef = useRef(false);
  const miningRuntimeRef = useRef<MiningRuntime | null>(null);
  const payoutsControllerRef = useRef<PayoutsController | null>(null);
  const leaderTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const ready = view.status === "ready";
  const readOnly = !ready;

  const checkUpdates = useCallback(async (): Promise<void> => {
    if (updateCheckRef.current) return;
    updateCheckRef.current = true;
    setUpdateState({ kind: "checking" });
    try {
      const check = await checkForUpdate({
        manifestUrl: resolveManifestUrl(process.env, config.channel),
        channel: config.channel,
        currentVersion: MINER_VERSION,
        platform: process.platform,
        arch: process.arch,
        fetchImpl: (input, init) => globalThis.fetch(input, init),
      });
      const checkedAt = `${new Date().toISOString().slice(11, 19)}Z`;
      if (check.comparison > 0) {
        setUpdateState({
          kind: "available",
          version: check.release.version,
          channel: config.channel,
          checkedAt,
        });
      } else if (check.comparison < 0) {
        setUpdateState({
          kind: "ahead",
          version: check.release.version,
          channel: config.channel,
          checkedAt,
        });
      } else {
        setUpdateState({ kind: "up-to-date", version: MINER_VERSION, checkedAt });
      }
    } catch (error) {
      const code = error instanceof UpdateError ? error.code : "update.check_failed";
      const message = error instanceof Error ? error.message : String(error);
      setUpdateState({ kind: "error", code, message });
    } finally {
      updateCheckRef.current = false;
    }
  }, [config.channel]);

  useEffect(() => {
    if (config.autoUpdate === "notify") void checkUpdates();
  }, [config.autoUpdate, checkUpdates]);

  useEffect(() => {
    return () => {
      if (leaderTimerRef.current !== null) clearTimeout(leaderTimerRef.current);
    };
  }, []);

  useEffect(() => {
    const rigId = view.rigId;
    if (!ready || rigId === null) {
      setMiningView(null);
      return;
    }
    const runtime = createMiningRuntime({
      wsUrl: config.wsUrl,
      rigId,
      scorerPath: config.scorerPath,
      device: config.device,
      ...(config.accountingMode === null ? {} : { accountingMode: config.accountingMode }),
      clientVersion: MINER_VERSION,
      env: process.env,
    });
    miningRuntimeRef.current = runtime;
    setMiningView(runtime.snapshot);
    const unsubscribe = runtime.subscribe((next) => setMiningView(next));
    runtime.start();
    return () => {
      unsubscribe();
      if (miningRuntimeRef.current === runtime) miningRuntimeRef.current = null;
      runtime.stop();
    };
  }, [ready, view.rigId, config.wsUrl, config.scorerPath, config.device, config.accountingMode]);

  useEffect(() => {
    if (!ready || view.rigId === null) {
      setPayoutsView(null);
      return;
    }
    const controller = new PayoutsController({
      client: new PayoutsClient({ apiUrl: config.apiUrl, rigToken: view.rigId }),
    });
    payoutsControllerRef.current = controller;
    setPayoutsView(controller.snapshot);
    const unsubscribe = controller.subscribe((next) => setPayoutsView(next));
    void controller.refresh();
    return () => {
      unsubscribe();
      if (payoutsControllerRef.current === controller) payoutsControllerRef.current = null;
      controller.stop();
    };
  }, [ready, view.rigId, config.apiUrl]);

  const miningSnapshot = useMemo(
    () =>
      miningView ??
      initialMiningView({
        rigConfigured: ready,
        rigLabel: view.maskedRigId,
        endpoint: config.wsUrl,
        device: config.device,
      }),
    [miningView, ready, view.maskedRigId, config.wsUrl, config.device],
  );

  function appendRigInput(text: string): void {
    setRigInput((current) =>
      Array.from(current + text)
        .slice(0, RIG_ID_MAX_LENGTH)
        .join(""),
    );
  }

  function backspaceRigInput(): void {
    setRigInput((current) => Array.from(current).slice(0, -1).join(""));
  }

  async function submitRig(): Promise<void> {
    if (savingRigRef.current) return;
    const previous = view.status;
    savingRigRef.current = true;
    setSavingRig(true);
    setRigError(null);
    try {
      const next = await manager.replace(rigInput);
      setView(next);
      setEditingRig(false);
      setRigInput("");
      setNotice(previous === "ready" ? "rig credential replaced" : null);
      if (previous !== "ready") setPage("dashboard");
    } catch (error) {
      setRigError(rigErrorInfo(error));
    } finally {
      savingRigRef.current = false;
      setSavingRig(false);
    }
  }

  function cancelRigEdit(): void {
    if (!ready) {
      setRigInput("");
      setRigError(null);
      return;
    }
    setEditingRig(false);
    setRigInput("");
    setRigError(null);
  }

  function quitNow(): void {
    miningRuntimeRef.current?.stop();
    onQuit();
  }

  async function performForgetRig(): Promise<void> {
    setConfirmForgetRig(false);
    try {
      const next = await manager.clear();
      setView(next);
      setEditingRig(true);
      setRigInput("");
      setRigError(null);
      setNotice("rig credential cleared; enter a Rig ID to reconnect");
    } catch (error) {
      setNotice(rigErrorInfo(error).message);
    }
  }

  useKeyboard((key: KeyEvent) => {
    if (key.ctrl && key.name === "c") {
      quitNow();
      return;
    }

    if (showHelp) {
      if (key.name === "escape" || key.name === "?") setShowHelp(false);
      return;
    }

    if (confirmQuit) {
      if (key.name === "return") {
        quitNow();
      } else if (key.name === "escape") {
        setConfirmQuit(false);
      }
      return;
    }

    if (confirmForgetRig) {
      if (key.name === "return") {
        void performForgetRig();
      } else if (key.name === "escape") {
        setConfirmForgetRig(false);
      }
      return;
    }

    if (editingRig) {
      if (key.name === "return") {
        void submitRig();
        return;
      }
      if (key.name === "backspace") {
        backspaceRigInput();
        return;
      }
      if (key.name === "escape") {
        if (rigError !== null) {
          setRigError(null);
        } else {
          cancelRigEdit();
        }
        return;
      }
      if (key.name === "?") {
        setShowHelp(true);
        return;
      }
      const text = printableText(key);
      if (text !== null) appendRigInput(text);
      return;
    }

    if (key.name === "?") {
      setShowHelp(true);
      return;
    }

    if (leader !== null) {
      if (leaderTimerRef.current !== null) clearTimeout(leaderTimerRef.current);
      leaderTimerRef.current = null;
      setLeader(null);
      if (key.name === "escape") return;
      const target = LEADER_PAGES[key.name];
      if (target !== undefined) setPage(target);
      return;
    }

    if (key.name === "g" && !key.shift && !key.ctrl && !key.meta) {
      setLeader("g");
      if (leaderTimerRef.current !== null) clearTimeout(leaderTimerRef.current);
      leaderTimerRef.current = setTimeout(() => {
        leaderTimerRef.current = null;
        setLeader(null);
      }, LEADER_TIMEOUT_MS);
      return;
    }

    if (page === "settings" && key.name === "u" && !key.ctrl && !key.meta) {
      void checkUpdates();
      return;
    }
    if (page === "settings" && key.name === "e" && !key.ctrl && !key.meta) {
      setEditingRig(true);
      setRigInput("");
      setRigError(null);
      setNotice(null);
      return;
    }
    if (page === "settings" && key.name === "x" && !key.ctrl && !key.meta) {
      setConfirmForgetRig(true);
      return;
    }

    if (key.name === "q" && !key.ctrl && !key.meta) {
      const pending = miningSnapshot.shares.inflight + miningSnapshot.shares.queued;
      if (pending > 0) {
        setConfirmQuit(true);
        return;
      }
      quitNow();
      return;
    }

    if (key.name === "r" && !key.shift && !key.ctrl && !key.meta) {
      if (page === "payouts") {
        payoutsControllerRef.current?.refresh();
        return;
      }
      miningRuntimeRef.current?.refresh();
      return;
    }
    if ((key.name === "R" || (key.name === "r" && key.shift)) && !key.ctrl && !key.meta) {
      const runtime = miningRuntimeRef.current;
      runtime?.reconnect();
      runtime?.retryScorer();
      return;
    }

    if (page === "mining" && (key.name === "space" || key.sequence === " ")) {
      const runtime = miningRuntimeRef.current;
      if (runtime !== null) runtime.setPaused(!miningSnapshot.paused);
      return;
    }

    const direct = pageForNumber(key.name);
    if (direct !== null) {
      setPage(direct);
      return;
    }
    if (key.name === "[" || key.name === "bracketleft") {
      setPage((current) => cyclePage(current, -1));
      return;
    }
    if (key.name === "]" || key.name === "bracketright") {
      setPage((current) => cyclePage(current, 1));
      return;
    }
    if (key.name === "left" || key.name === "up") {
      setPage((current) => cyclePage(current, -1));
      return;
    }
    if (key.name === "right" || key.name === "down" || (key.name === "tab" && !key.shift)) {
      setPage((current) => cyclePage(current, 1));
      return;
    }
    if (key.name === "tab" && key.shift) {
      setPage((current) => cyclePage(current, -1));
    }
  });

  usePaste((event) => {
    if (!editingRig || showHelp || confirmForgetRig) return;
    const text = Array.from(decodePasteBytes(event.bytes))
      .filter((character) => {
        const code = character.codePointAt(0) ?? 0;
        return code >= 0x20 && code !== 0x7f;
      })
      .join("");
    if (text.length > 0) appendRigInput(text);
  });

  const frameWidth = Math.min(MAX_FRAME_WIDTH, width);
  const contentWidth = Math.max(1, frameWidth - 2);

  if (width < MIN_WIDTH || height < MIN_HEIGHT) {
    return <SizeGate theme={theme} width={width} height={height} />;
  }

  let body: ReactNode;
  if (showHelp) {
    body = (
      <HelpOverlay theme={theme} width={contentWidth} page={page} hasRig={ready && !editingRig} />
    );
  } else if (confirmQuit) {
    body = (
      <QuitPendingDialog
        theme={theme}
        width={contentWidth}
        inflight={miningSnapshot.shares.inflight}
        queued={miningSnapshot.shares.queued}
      />
    );
  } else if (confirmForgetRig) {
    body = <ForgetRigDialog theme={theme} width={contentWidth} />;
  } else if (editingRig || readOnly) {
    body = (
      <RigPromptPage
        theme={theme}
        width={contentWidth}
        value={rigInput}
        error={rigError}
        warning={view.warning}
        saving={savingRig}
        canCancel={ready}
        storagePath={view.storagePath}
        apiUrl={config.apiUrl}
      />
    );
  } else {
    switch (page) {
      case "dashboard":
        body = (
          <DashboardPage
            theme={theme}
            width={contentWidth}
            apiUrl={config.apiUrl}
            rig={view}
            snapshot={miningSnapshot}
          />
        );
        break;
      case "mining":
        body = <MiningPage theme={theme} width={contentWidth} snapshot={miningSnapshot} />;
        break;
      case "ann":
        body = <AnnPage theme={theme} width={contentWidth} snapshot={miningSnapshot} />;
        break;
      case "payouts":
        body = (
          <PayoutsPage
            theme={theme}
            width={contentWidth}
            view={payoutsView ?? EMPTY_PAYOUTS_VIEW}
          />
        );
        break;
      case "settings":
        body = (
          <SettingsPage
            theme={theme}
            width={contentWidth}
            config={config}
            rig={view}
            notice={notice}
            version={MINER_VERSION}
            installPath={installPath}
            update={updateState}
          />
        );
        break;
    }
  }

  const showUpdateBanner = updateState.kind === "available" && page !== "settings" && ready;

  return (
    <box style={{ width: "100%", height: "100%", flexDirection: "row", justifyContent: "center" }}>
      <box style={{ width: frameWidth, height: "100%", flexDirection: "column" }}>
        <Header
          theme={theme}
          width={contentWidth}
          epoch={miningSnapshot.epoch}
          connection={miningSnapshot.connection}
          rttMs={miningSnapshot.rttMs}
        />
        <Nav theme={theme} page={page} hasRig={ready} />
        {showUpdateBanner && updateState.kind === "available" ? (
          <UpdateBanner
            theme={theme}
            width={contentWidth}
            version={updateState.version}
            channel={updateState.channel}
          />
        ) : null}
        <box
          style={{
            flexGrow: 1,
            flexDirection: "column",
            paddingLeft: 1,
            paddingRight: 1,
            paddingTop: 1,
          }}
        >
          {body}
        </box>
        <StatusBar theme={theme} rig={view} snapshot={miningSnapshot} />
        <KeyHints theme={theme} page={page} hasRig={ready && !editingRig} />
      </box>
    </box>
  );
}

function printableText(key: KeyEvent): string | null {
  if (key.ctrl || key.meta) return null;
  const characters = Array.from(key.sequence);
  if (characters.length !== 1) return null;
  const character = characters[0];
  if (character === undefined) return null;
  const code = character.codePointAt(0) ?? 0;
  if (code < 0x20 || code === 0x7f) return null;
  return character;
}
