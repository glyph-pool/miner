import { decodePasteBytes, type KeyEvent } from "@opentui/core";
import { useKeyboard, usePaste, useTerminalDimensions } from "@opentui/react";
import { type ReactNode, useMemo, useRef, useState } from "react";
import { Header } from "./components/header";
import { KeyHints } from "./components/keymap";
import { HelpOverlay, SignOutDialog, SizeGate } from "./components/modal";
import { Nav } from "./components/nav";
import { StatusBar } from "./components/status-bar";
import { type AuthErrorInfo, authErrorInfo } from "./lib/auth";
import type { SessionManager, SessionView } from "./lib/auth/session";
import type { ResolvedConfig } from "./lib/config";
import { cyclePage, type PageId, pageForNumber } from "./lib/store/routing";
import { AnnPage } from "./pages/ann";
import { DashboardPage } from "./pages/dashboard";
import { type LoginForm, LoginPage } from "./pages/login";
import { MiningPage } from "./pages/mining";
import { PayoutsPage } from "./pages/payouts";
import { SettingsPage } from "./pages/settings";
import { createTheme } from "./theme";

const MIN_WIDTH = 80;
const MIN_HEIGHT = 24;
const MAX_FRAME_WIDTH = 120;
const MAX_USERNAME_LENGTH = 128;
const MAX_PASSWORD_LENGTH = 256;

export interface AppProps {
  config: ResolvedConfig;
  manager: SessionManager;
  initialView: SessionView;
  initialError: AuthErrorInfo | null;
  onQuit: () => void;
}

export function App({ config, manager, initialView, initialError, onQuit }: AppProps) {
  const { width, height } = useTerminalDimensions();
  const theme = useMemo(
    () => createTheme(config.theme, config.ascii),
    [config.theme, config.ascii],
  );

  const [page, setPage] = useState<PageId>("dashboard");
  const [view, setView] = useState<SessionView>(initialView);
  const [authError, setAuthError] = useState<AuthErrorInfo | null>(initialError);
  const [form, setForm] = useState<LoginForm>({
    username: initialView.username ?? config.username,
    password: "",
    field: "username",
  });
  const formRef = useRef(form);

  function commitForm(next: LoginForm): void {
    formRef.current = next;
    setForm(next);
  }
  const [submitting, setSubmitting] = useState(false);
  const [showHelp, setShowHelp] = useState(false);
  const [confirmSignOut, setConfirmSignOut] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [apiReachable, setApiReachable] = useState<boolean | null>(
    initialError?.code === "auth.network"
      ? false
      : initialView.status === "signed-in"
        ? true
        : null,
  );
  const submittingRef = useRef(false);
  const refreshingRef = useRef(false);

  const signedIn = view.status === "signed-in";

  function appendField(text: string): void {
    const current = formRef.current;
    const limit = current.field === "username" ? MAX_USERNAME_LENGTH : MAX_PASSWORD_LENGTH;
    const existing = current.field === "username" ? current.username : current.password;
    const next = Array.from(existing + text)
      .slice(0, limit)
      .join("");
    commitForm(
      current.field === "username"
        ? { ...current, username: next }
        : { ...current, password: next },
    );
  }

  function backspaceField(): void {
    const current = formRef.current;
    const existing = current.field === "username" ? current.username : current.password;
    const next = Array.from(existing).slice(0, -1).join("");
    commitForm(
      current.field === "username"
        ? { ...current, username: next }
        : { ...current, password: next },
    );
  }

  async function submitLogin(): Promise<void> {
    if (submittingRef.current) return;
    const current = formRef.current;
    const username = current.username;
    if (username.trim().length === 0 || current.password.length === 0) {
      setAuthError({
        code: "auth.fields_required",
        message: "username and password are required",
        status: null,
        retryAfterSeconds: null,
      });
      return;
    }

    submittingRef.current = true;
    setSubmitting(true);
    setAuthError(null);
    try {
      const next = await manager.signIn(username, current.password);
      setView(next);
      setApiReachable(true);
      setPage("dashboard");
      setNotice(null);
      commitForm({ ...formRef.current, password: "", field: "username" });
    } catch (error) {
      const info = authErrorInfo(error);
      setAuthError(info);
      setApiReachable(info.code !== "auth.network");
      commitForm({ ...formRef.current, password: "", field: "password" });
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }
  }

  async function refreshSession(): Promise<void> {
    if (refreshingRef.current || !signedIn) return;
    refreshingRef.current = true;
    try {
      const next = await manager.refresh();
      setView(next);
      setAuthError(null);
      setApiReachable(true);
      setNotice("session refreshed");
    } catch (error) {
      const info = authErrorInfo(error);
      setAuthError(info);
      setApiReachable(info.code !== "auth.network");
      if (info.code === "auth.session_expired") {
        const next = await manager.invalidate();
        setView(next);
        commitForm({
          ...formRef.current,
          username: next.username ?? formRef.current.username,
          password: "",
        });
      }
    } finally {
      refreshingRef.current = false;
    }
  }

  async function performSignOut(): Promise<void> {
    setConfirmSignOut(false);
    setNotice(null);
    const result = await manager.signOut();
    setView(result.view);
    setAuthError(result.error);
    setApiReachable(null);
    setPage("dashboard");
    commitForm({
      username: result.view.username ?? config.username,
      password: "",
      field: "username",
    });
  }

  useKeyboard((key: KeyEvent) => {
    if (key.ctrl && key.name === "c") {
      onQuit();
      return;
    }

    if (showHelp) {
      if (key.name === "escape" || key.name === "?") setShowHelp(false);
      return;
    }

    if (confirmSignOut) {
      if (key.name === "return") {
        void performSignOut();
      } else if (key.name === "escape") {
        setConfirmSignOut(false);
      }
      return;
    }

    if (!signedIn) {
      if (key.name === "tab") {
        commitForm({
          ...formRef.current,
          field: formRef.current.field === "username" ? "password" : "username",
        });
        return;
      }
      if (key.name === "return") {
        void submitLogin();
        return;
      }
      if (key.name === "backspace") {
        backspaceField();
        return;
      }
      if (key.name === "escape") {
        if (authError !== null) {
          setAuthError(null);
        } else if (formRef.current.field === "username") {
          commitForm({ ...formRef.current, username: "" });
        } else {
          commitForm({ ...formRef.current, password: "" });
        }
        return;
      }
      if (key.name === "?") {
        setShowHelp(true);
        return;
      }
      const text = printableText(key);
      if (text !== null) appendField(text);
      return;
    }

    if (key.name === "q" && !key.ctrl && !key.meta) {
      onQuit();
      return;
    }
    if (key.name === "?") {
      setShowHelp(true);
      return;
    }
    if (key.name === "l" && key.shift) {
      if (page === "settings") setConfirmSignOut(true);
      return;
    }
    const direct = pageForNumber(key.name);
    if (direct !== null) {
      setPage(direct);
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
      return;
    }
    if (key.name === "r") {
      void refreshSession();
    }
  });

  usePaste((event) => {
    if (signedIn || showHelp || confirmSignOut) return;
    const text = Array.from(decodePasteBytes(event.bytes))
      .filter((character) => {
        const code = character.codePointAt(0) ?? 0;
        return code >= 0x20 && code !== 0x7f;
      })
      .join("");
    if (text.length > 0) appendField(text);
  });

  const frameWidth = Math.min(MAX_FRAME_WIDTH, width);
  const contentWidth = Math.max(1, frameWidth - 2);

  if (width < MIN_WIDTH || height < MIN_HEIGHT) {
    return <SizeGate theme={theme} width={width} height={height} />;
  }

  let body: ReactNode;
  if (showHelp) {
    body = <HelpOverlay theme={theme} width={contentWidth} page={page} signedIn={signedIn} />;
  } else if (confirmSignOut) {
    body = <SignOutDialog theme={theme} width={contentWidth} />;
  } else if (!signedIn) {
    body = (
      <LoginPage
        theme={theme}
        width={contentWidth}
        form={form}
        error={authError}
        submitting={submitting}
        keyringAvailable={view.keyringAvailable}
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
            session={view}
            error={authError}
          />
        );
        break;
      case "mining":
        body = <MiningPage theme={theme} width={contentWidth} />;
        break;
      case "ann":
        body = <AnnPage theme={theme} width={contentWidth} />;
        break;
      case "payouts":
        body = <PayoutsPage theme={theme} width={contentWidth} />;
        break;
      case "settings":
        body = (
          <SettingsPage
            theme={theme}
            width={contentWidth}
            config={config}
            session={view}
            notice={notice}
          />
        );
        break;
    }
  }

  const connection = signedIn ? "session valid · pool not connected" : "signed out";

  return (
    <box style={{ width: "100%", height: "100%", flexDirection: "row", justifyContent: "center" }}>
      <box style={{ width: frameWidth, height: "100%", flexDirection: "column" }}>
        <Header theme={theme} connection={connection} width={contentWidth} />
        <Nav theme={theme} page={page} signedIn={signedIn} />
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
        <StatusBar theme={theme} session={view} apiReachable={apiReachable} />
        <KeyHints theme={theme} page={page} signedIn={signedIn} />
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
