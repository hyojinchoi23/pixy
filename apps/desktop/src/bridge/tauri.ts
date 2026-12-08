import { invoke } from "@tauri-apps/api/core"
import { listen } from "@tauri-apps/api/event"
import { getCurrentWindow } from "@tauri-apps/api/window"
import { openUrl } from "@tauri-apps/plugin-opener"
import type { CommandFields, Platform, PixyBridge, StoredQuery, WindowControls } from "./bridge"
import type { AttachInfo, BridgeBatch, BridgeError, ConnectReply, SessionSummary, StoredSession } from "./types"

export class TauriBridge implements PixyBridge {
  connect(): Promise<ConnectReply> {
    return invoke<ConnectReply>("connect")
  }

  nextBatch(after: number): Promise<BridgeBatch | null> {
    return invoke<BridgeBatch | null>("next_batch", { after })
  }

  async setOpenSessions(ids: string[]): Promise<void> {
    await invoke<null>("set_open_sessions", { ids })
  }

  listSessions(): Promise<SessionSummary[]> {
    return invoke<SessionSummary[]>("list_sessions")
  }

  listStored(query: StoredQuery): Promise<StoredSession[]> {
    return invoke<StoredSession[]>("list_stored", query)
  }

  createSession(cwd: string, args?: string[]): Promise<AttachInfo> {
    return invoke<AttachInfo>("create_session", args === undefined ? { cwd } : { cwd, args })
  }

  attachSession(session: string, since: number, expectedConversationId?: string): Promise<AttachInfo> {
    return invoke<AttachInfo>("attach_session", { session, since, expectedConversationId })
  }

  async detachSession(session: string): Promise<void> {
    await invoke<null>("detach_session", { session })
  }

  async closeSession(session: string): Promise<void> {
    await invoke<null>("close_session", { session })
  }

  request(session: string, kind: string, fields: CommandFields): Promise<unknown> {
    return invoke<unknown>("session_request", { session, kind, fields })
  }

  async quitAndStopSessions(): Promise<void> {
    await invoke<null>("quit_and_stop_sessions")
  }

  onQuitFailure(listener: (error: BridgeError) => void): () => void {
    let active = true
    const subscribed = listen<BridgeError>("pixy://quit-failed", ({ payload }) => {
      if (active) listener(payload)
    }).catch((error: unknown) => console.error("Pixy could not listen for native quit failures.", error))
    return () => {
      active = false
      void subscribed.then((unlisten) => unlisten?.()).catch((error: unknown) =>
        console.error("Pixy could not remove the native quit failure listener.", error))
    }
  }
}

export function tauriOpenUrl(url: string): void {
  openUrl(url).catch((error: unknown) => console.error("Pixy could not open the link in your browser.", error))
}

function detectPlatform(userAgent: string): Platform {
  if (/Mac/i.test(userAgent)) return "macos"
  if (/Windows/i.test(userAgent)) return "windows"
  if (/Linux|X11/i.test(userAgent)) return "linux"
  return "web"
}

export function tauriWindowControls(): WindowControls {
  const window = getCurrentWindow()
  return {
    platform: detectPlatform(navigator.userAgent),
    minimize: () => window.minimize(),
    toggleMaximize: () => window.toggleMaximize(),
    isMaximized: () => window.isMaximized(),
    close: () => window.close(),
    startDragging: () => window.startDragging(),
  }
}
