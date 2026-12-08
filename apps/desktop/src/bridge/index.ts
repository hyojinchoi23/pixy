import type { PixyBridge, WindowControls } from "./bridge"
import { FixtureBridge, fixtureOpenUrl, fixtureWindowControls } from "./fixture"
import { TauriBridge, tauriOpenUrl, tauriWindowControls } from "./tauri"

export type { CommandFields, Platform, PixyBridge, StoredQuery, WindowControls } from "./bridge"
export type * from "./types"

export type BridgeKit = { bridge: PixyBridge; windowControls: WindowControls; openUrl: (url: string) => void }

export function createBridge(): BridgeKit {
  if ("__TAURI_INTERNALS__" in window) {
    return { bridge: new TauriBridge(), windowControls: tauriWindowControls(), openUrl: tauriOpenUrl }
  }
  return { bridge: new FixtureBridge(), windowControls: fixtureWindowControls, openUrl: fixtureOpenUrl }
}
