/**
 * Relay WebSocket connection: Ed25519 handshake, reconnect with backoff
 * [1,2,5,10,30]s capped at 30s, 70s idle watchdog. Uses Node 22's global
 * WebSocket — zero runtime deps.
 */
import { decodeFrame, encodeControl, type Control } from "./wire.ts";
import { ed25519PublicFromPrivate, ed25519PrivateFromSecret, signNonce, x25519PublicFromSecret } from "./crypto.ts";
import type { BridgeConfig } from "./config.ts";

export const BACKOFF_MS = [1000, 2000, 5000, 10000, 30000];
/** Watchdog cadence: check socket liveness and send an app-level keepalive. */
export const WATCHDOG_MS = 20_000;

export type ConnStatus = "disconnected" | "connecting" | "handshaking" | "connected";

export interface ConnectionHandlers {
  onControl: (control: Control) => void;
  onMsg: (text: string) => void;
  onStatus: (status: ConnStatus) => void;
  /** Fired after every (re)connect following a successful handshake. */
  onReconnected: () => void;
  log: (level: "info" | "warn" | "error", msg: string) => void;
}

export class RelayConnection {
  private ws: WebSocket | null = null;
  private attempt = 0;
  private stopped = true;
  private watchdog: ReturnType<typeof setInterval> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private authed = false;

  constructor(
    private readonly config: BridgeConfig,
    private readonly handlers: ConnectionHandlers,
  ) {}

  start(): void {
    this.stopped = false;
    this.scheduleConnect();
  }

  stop(): void {
    this.stopped = true;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    if (this.watchdog) clearInterval(this.watchdog);
    this.watchdog = null;
    this.ws?.close();
    this.ws = null;
  }

  get isConnected(): boolean {
    return this.authed;
  }

  send(text: string): boolean {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(text);
      return true;
    }
    return false;
  }

  sendControl(control: Control): boolean {
    return this.send(encodeControl(control));
  }

  private scheduleConnect(): void {
    if (this.stopped) return;
    const delay = this.attempt === 0 ? 0 : Math.min(BACKOFF_MS[Math.min(this.attempt - 1, BACKOFF_MS.length - 1)], 30_000);
    this.reconnectTimer = setTimeout(() => this.connect(), delay);
  }

  private connect(): void {
    if (this.stopped) return;
    this.authed = false;
    this.handlers.onStatus("connecting");
    let ws: WebSocket;
    try {
      ws = new WebSocket(this.config.relayUrl);
    } catch (err) {
      this.handlers.log("warn", `relay connect failed: ${String(err)}`);
      this.attempt += 1;
      this.scheduleConnect();
      return;
    }
    this.ws = ws;

    ws.onopen = () => {
      this.handlers.onStatus("handshaking");
      const pubkey = ed25519PublicFromPrivate(
        ed25519PrivateFromSecret(this.config.ed25519SecretB64),
      );
      this.sendControl({
        kind: "hello",
        pubkey,
        room: this.config.room,
        x25519: x25519PublicFromSecret(this.config.x25519SecretB64),
        e2ee: true,
      });
      this.startWatchdog();
    };

    ws.onmessage = (ev: MessageEvent) => {
      const text = typeof ev.data === "string" ? ev.data : Buffer.from(ev.data as ArrayBuffer).toString("utf8");
      let frame;
      try {
        frame = decodeFrame(text);
      } catch (err) {
        this.handlers.log("warn", `bad frame from relay: ${String(err)}`);
        return;
      }
      if (frame.type === "control") {
        const control = frame.body as Control;
        this.handleControl(control);
      } else {
        this.handlers.onMsg(text);
      }
    };

    ws.onclose = () => {
      this.stopWatchdog();
      this.ws = null;
      const wasAuthed = this.authed;
      this.authed = false;
      this.handlers.onStatus("disconnected");
      if (wasAuthed) this.attempt = 0; // clean drop: reset backoff
      else this.attempt += 1;
      this.scheduleConnect();
    };

    ws.onerror = () => {
      // onclose follows; nothing to do here.
    };
  }

  private handleControl(control: Control): void {
    switch (control.kind) {
      case "challenge": {
        const sig = signNonce(this.config.ed25519SecretB64, control.nonce);
        this.sendControl({ kind: "auth", sig });
        return;
      }
      case "auth_ok": {
        this.authed = true;
        this.attempt = 0;
        this.handlers.onStatus("connected");
        this.handlers.onReconnected();
        return;
      }
      case "error": {
        if (control.code === "auth_failed") {
          this.handlers.log("error", `relay rejected bridge identity: ${control.message}`);
          this.stopped = true; // bad key: do not retry forever
        } else {
          this.handlers.log("warn", `relay error: ${control.code}: ${control.message}`);
        }
        return;
      }
      default:
        this.handlers.onControl(control);
    }
  }

  private startWatchdog(): void {
    this.stopWatchdog();
    // The relay's keepalive is a protocol-level Ping, which the WHATWG
    // WebSocket API answers automatically but never exposes to JS — so an
    // inbound-idle timer would fire on a perfectly healthy connection.
    // Instead: every WATCHDOG_MS, verify the socket is still OPEN and push
    // an application-level `pong` (the relay explicitly accepts it from
    // bridges). A failed send or a non-OPEN socket means reconnect.
    this.watchdog = setInterval(() => {
      if (this.stopped) return;
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
        this.handlers.log("warn", "relay connection lost; reconnecting");
        this.ws?.close();
        return;
      }
      if (!this.sendControl({ kind: "pong" })) {
        this.handlers.log("warn", "relay keepalive failed; reconnecting");
        this.ws?.close();
      }
    }, WATCHDOG_MS);
  }

  private stopWatchdog(): void {
    if (this.watchdog) clearInterval(this.watchdog);
    this.watchdog = null;
  }
}