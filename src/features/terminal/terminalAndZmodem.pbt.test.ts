// Property-based tests covering terminal input/CWD/history scope, ZMODEM FSM & watchdog, and UTF-16/ANSI trim safety
import fc from "fast-check";
import { afterEach, describe, expect, it, vi } from "vitest";
import { resolveHistoryScope } from "../history/historyScopeModel";
import { parseOsc7Cwd, parseSimpleCdTarget, trackTerminalInput } from "./terminalCwd";
import { useTerminalStore } from "./terminalStore";
import { ZmodemStartupObserver } from "./zmodemDiagnostics";
import {
  abortActiveZmodemTransfer,
  clearTerminalZmodemControllersForTest,
  consumeTerminalZmodemData,
} from "./zmodemTransfer";

const ZRQINIT_HEX = new TextEncoder().encode("**\x18B00000000000000\r\n\x11");

function splitBytes(buf: Uint8Array, cuts: number[]): Uint8Array[] {
  const sorted = [...cuts.map((c) => c % (buf.length + 1))].sort((a, b) => a - b);
  const out: Uint8Array[] = [];
  let prev = 0;
  for (const cut of sorted) {
    if (cut > prev) out.push(buf.slice(prev, cut));
    prev = cut;
  }
  if (prev < buf.length) out.push(buf.slice(prev));
  return out.length ? out : [new Uint8Array()];
}

describe("Terminal, History Scope & ZMODEM PBT Invariants", () => {
  afterEach(() => {
    clearTerminalZmodemControllersForTest();
    vi.useRealTimers();
  });

  it("PBT-5.1: trackTerminalInput is chunk-split invariant for printable commands & CRLF", () => {
    fc.assert(
      fc.property(
        fc.array(fc.stringMatching(/^[a-zA-Z0-9 _./-]{1,20}$/), { minLength: 1, maxLength: 5 }),
        fc.array(fc.nat(200), { minLength: 1, maxLength: 16 }),
        (cmds, cuts) => {
          const full = cmds.map((c) => `${c}\r\n`).join("");
          const whole = trackTerminalInput("", full);
          const sorted = [...cuts.map((c) => c % (full.length + 1))].sort((a, b) => a - b);
          let buf = "";
          const submitted: string[] = [];
          let prev = 0;
          for (const cut of [...sorted, full.length]) {
            if (cut <= prev) continue;
            const part = full.slice(prev, cut);
            // Keep \r\n pair intact when testing CRLF single-submit equivalence
            if (part.endsWith("\r") && full[cut] === "\n") continue;
            const res = trackTerminalInput(buf, part);
            buf = res.buffer;
            submitted.push(...res.submittedCommands);
            prev = cut;
          }
          expect(submitted).toEqual(whole.submittedCommands);
          expect(buf).toBe(whole.buffer);
        },
      ),
      { numRuns: 100 },
    );
  });

  it("PBT-5.1: parseOsc7Cwd & parseSimpleCdTarget reject control characters and shell metacharacters", () => {
    fc.assert(
      fc.property(fc.stringMatching(/^[a-zA-Z0-9_-]{1,24}$/), (seg) => {
        const parsed = parseOsc7Cwd(`file://localhost/${seg}`);
        expect(parsed).toBe(`/${seg}`);
        expect(parseSimpleCdTarget(`cd /${seg}; rm -rf /`)).toBeNull();
      }),
      { numRuns: 100 },
    );
  });

  it("PBT-5.2: resolveHistoryScope isolates saved local sessions from shared local profiles and excludes RDP", () => {
    fc.assert(
      fc.property(
        fc.stringMatching(/^[a-z0-9-]{4,16}$/),
        fc.stringMatching(/^[a-z0-9-]{4,16}$/),
        (savedId, profileId) => {
          expect(
            resolveHistoryScope({
              runtimeScopeKind: null,
              runtimeScopeId: null,
              savedSessionId: savedId,
              savedSessionType: "local",
              savedSessionLocalProfileId: profileId,
              defaultLocalProfileId: "default-local",
            }),
          ).toEqual({ scopeKind: "saved_session", scopeId: savedId });

          expect(
            resolveHistoryScope({
              runtimeScopeKind: null,
              runtimeScopeId: null,
              savedSessionId: savedId,
              savedSessionType: "rdp",
              savedSessionLocalProfileId: null,
              defaultLocalProfileId: "default-local",
            }),
          ).toEqual({ scopeKind: null, scopeId: null });
        },
      ),
      { numRuns: 100 },
    );
  });

  it("INV-04: bounded terminal output tail never starts with a lone UTF-16 low surrogate or partial CSI fragment", () => {
    const rtId = "rt-inv04-pbt";
    useTerminalStore.getState().forgetTerminalRuntime(rtId);
    // Construct >50k string where emoji + ANSI SGR cross the 50_000-char boundary
    const padding = "x".repeat(49_995);
    const boundary = "\x1b[38;2;255;0;0m🚀" + "y".repeat(50_000);
    useTerminalStore.getState().appendOutput(rtId, padding + boundary);
    const tail = useTerminalStore.getState().getOutputTail(rtId);
    const firstCode = tail.charCodeAt(0);
    expect(firstCode < 0xdc00 || firstCode > 0xdfff).toBe(true);
    expect(tail.startsWith("8;2;255;0;0m")).toBe(false);
    useTerminalStore.getState().forgetTerminalRuntime(rtId);
  });

  it("PBT-2.1: ZmodemStartupObserver detects headers across every chunk split without leaking surrounding text", () => {
    fc.assert(
      fc.property(
        fc.stringMatching(/^[a-zA-Z0-9 _.-]{1,24}$/),
        fc.stringMatching(/^[a-zA-Z0-9 _.-]{1,24}$/),
        fc.array(fc.nat(128), { minLength: 1, maxLength: 16 }),
        (secretPrefix, secretSuffix, cuts) => {
          const enc = new TextEncoder();
          const full = new Uint8Array([
            ...enc.encode(secretPrefix),
            ...ZRQINIT_HEX,
            ...enc.encode(secretSuffix),
          ]);
          const obs = new ZmodemStartupObserver();
          const found: string[] = [];
          for (const chunk of splitBytes(full, cuts)) {
            found.push(...obs.consume(chunk));
          }
          const expectedHex = Array.from(ZRQINIT_HEX.slice(0, -1))
            .map((b) => b.toString(16).padStart(2, "0"))
            .join(" ");
          expect(found).toHaveLength(1);
          expect(found[0]).toBe(expectedHex);
        },
      ),
      { numRuns: 100 },
    );
  });

  it("PBT-2.1: corrupted base64 recovers cleanly so subsequent normal terminal output renders", () => {
    fc.assert(
      fc.property(
        fc.string({ minLength: 1, maxLength: 40 }).filter((s) => !s.includes("**\x18B")),
        (normalOutput) => {
          clearTerminalZmodemControllersForTest();
          const chunks: string[] = [];
          const deps = { appendOutput: (_id: string, data: string) => chunks.push(data) };
          consumeTerminalZmodemData({ runtimeSessionId: "rt-b64", data: "", dataBase64: "!!!not-base64!!!" }, deps);
          consumeTerminalZmodemData({ runtimeSessionId: "rt-b64", data: normalOutput }, deps);
          expect(chunks.at(-1)).toBe(normalOutput);
        },
      ),
      { numRuns: 100 },
    );
  });

  it("INV-17: ZMODEM inactivity watchdog and user abort restore normal interactive mode when remote peer stalls", async () => {
    vi.useFakeTimers();
    const outputs: string[] = [];
    let abortedCount = 0;
    const fakeSession = {
      type: "receive" as const,
      on: vi.fn(),
      start: vi.fn(),
      abort: vi.fn(() => {
        abortedCount += 1;
      }),
      send_offer: vi.fn(),
      close: vi.fn(),
    };
    const fakeSentry = {
      consume: vi.fn(),
    };

    const deps = {
      appendOutput: (_id: string, data: string) => outputs.push(data),
      selectDownloadDirectory: vi.fn().mockResolvedValue("C:\\Downloads"),
      inactivityTimeoutMs: 500,
      createSentry: (options: { on_detect: (d: { confirm: () => typeof fakeSession; deny: () => void }) => void }) => {
        queueMicrotask(() => {
          options.on_detect({
            confirm: () => fakeSession,
            deny: vi.fn(),
          });
        });
        return fakeSentry;
      },
    };

    const rtId = "rt-zmodem-stall";
    consumeTerminalZmodemData(
      { runtimeSessionId: rtId, data: "", dataBase64: btoa("hello") },
      deps,
    );
    await Promise.resolve();
    await Promise.resolve();
    expect(fakeSession.start).toHaveBeenCalledTimes(1);

    // Peer dies silently -> watchdog fires after 500ms and aborts stuck session
    vi.advanceTimersByTime(600);
    expect(abortedCount).toBe(1);
    expect(outputs.join("")).toContain("超时无响应");
    expect(abortActiveZmodemTransfer(rtId)).toBe(false);
  });
});
