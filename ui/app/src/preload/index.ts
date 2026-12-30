//! The preload: builds `window.jkb` from the bridge contract and nothing else.
//
// It runs sandboxed (`sandbox: true`), so it may import only `electron` — the bridge contract's
// channel names are bundled in. It exposes named functions, never `ipcRenderer` itself: a
// renderer that could send on any channel could reach any handler main ever registers.

import { contextBridge, ipcRenderer, type IpcRendererEvent } from "electron";

import { BRIDGE_CHANNELS, type Appearance, type DesignFeedEvent, type ExecFeedEvent, type FloorFeedEvent, type JkbBridge, type NotifyFeedEvent, type SweepAnswer } from "../shared/bridge";
import type { ContainerRunEvent } from "../shared/containerRun";
import type { Forward } from "../shared/preview";
import type { TerminalEvent } from "../shared/terminal";

const bridge: JkbBridge = {
  hello: () => ipcRenderer.invoke(BRIDGE_CHANNELS.hello),
  op: (request) => ipcRenderer.invoke(BRIDGE_CHANNELS.op, request),
  info: () => ipcRenderer.invoke(BRIDGE_CHANNELS.info),
  terminal: {
    open: (spec, cols, rows) => ipcRenderer.invoke(BRIDGE_CHANNELS.terminalOpen, spec, cols, rows),
    write: (id, data) => ipcRenderer.send(BRIDGE_CHANNELS.terminalWrite, id, data),
    resize: (id, cols, rows) => ipcRenderer.send(BRIDGE_CHANNELS.terminalResize, id, cols, rows),
    close: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.terminalClose, id),
    ack: (id, chars) => ipcRenderer.send(BRIDGE_CHANNELS.terminalAck, id, chars),
    foreground: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.terminalForeground, id),
    drop: (id, bytes, name) => ipcRenderer.invoke(BRIDGE_CHANNELS.terminalDrop, id, bytes, name),
    onEvent: (listener) => {
      // Only the payload reaches the renderer, never the IPC event (whose `sender` is an
      // `ipcRenderer` that could send on any channel).
      const handler = (_event: IpcRendererEvent, payload: TerminalEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.terminalEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.terminalEvent, handler);
      };
    },
  },
  design: {
    subscribe: (topic) => ipcRenderer.invoke(BRIDGE_CHANNELS.designSubscribe, topic),
    unsubscribe: (topic) => ipcRenderer.send(BRIDGE_CHANNELS.designUnsubscribe, topic),
    onEvent: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: DesignFeedEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.designEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.designEvent, handler);
      };
    },
  },
  container: {
    status: () => ipcRenderer.invoke(BRIDGE_CHANNELS.containerStatus),
    run: (action) => ipcRenderer.invoke(BRIDGE_CHANNELS.containerRun, action),
    runs: () => ipcRenderer.invoke(BRIDGE_CHANNELS.containerRuns),
    stop: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.containerStop, id),
    output: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.containerOutput, id),
    onEvent: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: ContainerRunEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.containerEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.containerEvent, handler);
      };
    },
  },
  preview: {
    listeners: () => ipcRenderer.invoke(BRIDGE_CHANNELS.previewListeners),
    open: (containerPort, address) => ipcRenderer.invoke(BRIDGE_CHANNELS.previewOpen, containerPort, address),
    close: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.previewClose, id),
    list: () => ipcRenderer.invoke(BRIDGE_CHANNELS.previewList),
    onChange: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: readonly Forward[]): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.previewEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.previewEvent, handler);
      };
    },
  },
  notify: {
    subscribe: () => ipcRenderer.invoke(BRIDGE_CHANNELS.notifySubscribe),
    unsubscribe: () => ipcRenderer.send(BRIDGE_CHANNELS.notifyUnsubscribe),
    onEvent: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: NotifyFeedEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.notifyEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.notifyEvent, handler);
      };
    },
  },
  sessions: {
    place: (cwd) => ipcRenderer.invoke(BRIDGE_CHANNELS.sessionsPlace, cwd),
    sweep: () => ipcRenderer.invoke(BRIDGE_CHANNELS.sessionsSweep),
    onSwept: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: SweepAnswer): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.sessionsSwept, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.sessionsSwept, handler);
      };
    },
  },
  exec: {
    preview: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execPreview, id),
    prefetched: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execPrefetched, id),
    recheck: (id, nonce) => ipcRenderer.invoke(BRIDGE_CHANNELS.execRecheck, id, nonce),
    askBase: (id, nonce) => ipcRenderer.invoke(BRIDGE_CHANNELS.execAskBase, id, nonce),
    pin: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execPin, id),
    run: (id, shown) => ipcRenderer.invoke(BRIDGE_CHANNELS.execRun, id, shown),
    log: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execLog, id),
    chainPreview: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainPreview, id),
    chainPrefetched: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainPrefetched, id),
    chainRecheck: (id, nonce) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainRecheck, id, nonce),
    chainAskBase: (id, nonce) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainAskBase, id, nonce),
    chainRun: (id, shown) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainRun, id, shown),
    chainDecline: (id, note) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainDecline, id, note),
    chainStop: (id) => ipcRenderer.invoke(BRIDGE_CHANNELS.execChainStop, id),
    subscribe: () => ipcRenderer.invoke(BRIDGE_CHANNELS.execSubscribe),
    unsubscribe: () => ipcRenderer.send(BRIDGE_CHANNELS.execUnsubscribe),
    onEvent: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: ExecFeedEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.execEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.execEvent, handler);
      };
    },
  },
  code: {
    list: (dir, rel) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeList, dir, rel),
    read: (dir, rel) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeRead, dir, rel),
    worktrees: (dir) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeWorktrees, dir),
    changes: (dir, base) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeChanges, dir, base),
    file: (dir, path, oldPath, base) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeFile, dir, path, oldPath, base),
    branches: (dir, branches, refresh) => ipcRenderer.invoke(BRIDGE_CHANNELS.codeBranches, dir, branches, refresh),
  },
  floor: {
    watch: (ask) => ipcRenderer.invoke(BRIDGE_CHANNELS.floorWatch, ask),
    unwatch: (key) => ipcRenderer.send(BRIDGE_CHANNELS.floorUnwatch, key),
    visible: (visible) => ipcRenderer.send(BRIDGE_CHANNELS.floorVisible, visible),
    onEvent: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: FloorFeedEvent): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.floorEvent, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.floorEvent, handler);
      };
    },
  },
  appearance: {
    get: () => ipcRenderer.invoke(BRIDGE_CHANNELS.appearanceGet),
    set: (patch) => ipcRenderer.invoke(BRIDGE_CHANNELS.appearanceSet, patch),
    onChange: (listener) => {
      const handler = (_event: IpcRendererEvent, payload: Appearance): void => listener(payload);
      ipcRenderer.on(BRIDGE_CHANNELS.appearanceChanged, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.appearanceChanged, handler);
      };
    },
    onOpen: (listener) => {
      const handler = (): void => listener();
      ipcRenderer.on(BRIDGE_CHANNELS.appearanceOpen, handler);
      return () => {
        ipcRenderer.removeListener(BRIDGE_CHANNELS.appearanceOpen, handler);
      };
    },
  },
};

contextBridge.exposeInMainWorld("jkb", bridge);
