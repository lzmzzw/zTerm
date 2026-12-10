// Author: Liz
import fc from "fast-check";
import { describe, expect, it, vi } from "vitest";

import { resolveContextMenuPosition } from "../../components/contextMenuPosition";
import { resolveHistoryScope } from "../history/historyScopeModel";
import { parseOsc7Cwd, parseSimpleCdTarget, trackTerminalInput } from "./terminalCwd";
import { createTerminalCursorPresentation } from "./terminalCursorPresentation";
import {
  decodeTerminalBinaryFrame,
  TERMINAL_BINARY_FRAME_FLAG_RAW,
  TERMINAL_BINARY_FRAME_FLAG_UTF8,
  TERMINAL_BINARY_FRAME_HEADER_BYTES,
} from "./terminalOutputFlow";

function encodeTestFrame(generation: number, sequence: number, flags: number, payload: Uint8Array): Uint8Array {
  const frame = new Uint8Array(TERMINAL_BINARY_FRAME_HEADER_BYTES + payload.byteLength);
  const view = new DataView(frame.buffer);
  view.setUint32(0, generation >>> 0, true);
  view.setUint32(4, Math.floor(generation / 0x1_0000_0000) >>> 0, true);
  view.setUint32(8, sequence >>> 0, true);
  view.setUint32(12, Math.floor(sequence / 0x1_0000_0000) >>> 0, true);
  view.setUint8(16, flags);
  frame.set(payload, TERMINAL_BINARY_FRAME_HEADER_BYTES);
  return frame;
}

describe("Wave 4 PBT: binary channel codec, terminal CWD/cursor, history scope & context menu", () => {
  it("PBT-1.1: decodeTerminalBinaryFrame round-trips UTF-8 & raw binary payloads across ArrayBuffer/Uint8Array/number[]", () => {
    const encoder = new TextEncoder();
    fc.assert(
      fc.property(
        fc.integer({ min: 1, max: 1_000_000 }),
        fc.integer({ min: 1, max: 1_000_000 }),
        fc.string({ minLength: 0, maxLength: 120 }),
        fc.uint8Array({ minLength: 0, maxLength: 120 }),
        fc.constantFrom("u8", "ab", "arr"),
        (generation, sequence, text, rawPayload, transport) => {
          const utf8Payload = encoder.encode(text);
          const utf8Frame = encodeTestFrame(generation, sequence, TERMINAL_BINARY_FRAME_FLAG_UTF8, utf8Payload);
          const utf8Input = transport === "u8"
            ? utf8Frame
            : transport === "ab"
              ? (utf8Frame.buffer as ArrayBuffer)
              : Array.from(utf8Frame);
          const decodedText = decodeTerminalBinaryFrame(utf8Input);
          expect(decodedText).not.toBeNull();
          expect(decodedText?.generation).toBe(generation);
          expect(decodedText?.sequence).toBe(sequence);
          expect(decodedText?.data).toBe(text);
          expect(decodedText?.rawBytes).toBeUndefined();

          const rawFrame = encodeTestFrame(generation, sequence, TERMINAL_BINARY_FRAME_FLAG_RAW, rawPayload);
          const rawInput = transport === "u8"
            ? rawFrame
            : transport === "ab"
              ? (rawFrame.buffer as ArrayBuffer)
              : Array.from(rawFrame);
          const decodedRaw = decodeTerminalBinaryFrame(rawInput);
          expect(decodedRaw).not.toBeNull();
          expect(decodedRaw?.generation).toBe(generation);
          expect(decodedRaw?.sequence).toBe(sequence);
          expect(decodedRaw?.data).toBe("");
          expect(Array.from(decodedRaw?.rawBytes ?? [])).toEqual(Array.from(rawPayload));
        },
      ),
      { numRuns: 100 },
    );

    // Truncated frames or unknown flags cleanly return null.
    fc.assert(
      fc.property(fc.uint8Array({ minLength: 0, maxLength: TERMINAL_BINARY_FRAME_HEADER_BYTES - 1 }), (short) => {
        expect(decodeTerminalBinaryFrame(short)).toBeNull();
      }),
      { numRuns: 40 },
    );
    expect(decodeTerminalBinaryFrame(encodeTestFrame(1, 1, 0, new Uint8Array([65])))).toBeNull();
  });

  it("PBT-5.1: trackTerminalInput is chunk-split invariant for non-ESC/non-CRLF-split streams and handles Ctrl+C / backspace", () => {
    const tokenArb = fc.constantFrom("a", "b", "中", " ", "\b", "\x7f", "\x03", "\r", "\n");
    fc.assert(
      fc.property(
        fc.array(tokenArb, { minLength: 1, maxLength: 30 }),
        fc.integer({ min: 1, max: 7 }),
        (tokens, chunkSize) => {
          // Join without leaving any adjacent \r\n pair (including \r\n\n -> \r\n).
          let stream = tokens.join("");
          while (stream.includes("\r\n")) {
            stream = stream.replace(/\r\n/g, "\r");
          }
          const unsplit = trackTerminalInput("", stream);

          let buffer = "";
          const submitted: string[] = [];
          const chars = Array.from(stream);
          for (let i = 0; i < chars.length; i += chunkSize) {
            const piece = chars.slice(i, i + chunkSize).join("");
            const step = trackTerminalInput(buffer, piece);
            buffer = step.buffer;
            submitted.push(...step.submittedCommands);
          }
          expect(buffer).toBe(unsplit.buffer);
          expect(submitted).toEqual(unsplit.submittedCommands);
        },
      ),
      { numRuns: 100 },
    );

    // \r\n inside one chunk emits exactly ONE submission, never an extra empty command.
    fc.assert(
      fc.property(fc.stringMatching(/^[a-z0-9 _/-]{1,20}$/), (cmd) => {
        const result = trackTerminalInput("", `${cmd}\r\n`);
        expect(result.submittedCommands).toEqual([cmd]);
        expect(result.buffer).toBe("");
      }),
      { numRuns: 60 },
    );
  });

  it("PBT-5.1: parseSimpleCdTarget rejects shell metacharacters and round-trips safe targets; parseOsc7Cwd rejects control chars", () => {
    const safeSeg = fc.stringMatching(/^[A-Za-z0-9._/-]{1,24}$/).filter((s) => s !== "-");
    fc.assert(
      fc.property(safeSeg, (target) => {
        expect(parseSimpleCdTarget(`cd ${target}`)).toEqual({ target });
        expect(parseSimpleCdTarget(`cd "${target}"`)).toEqual({ target });
      }),
      { numRuns: 80 },
    );

    fc.assert(
      fc.property(
        fc.constantFrom(";", "&", "|", "`", "$", "*", "?", "<", ">"),
        safeSeg,
        (meta, seg) => {
          expect(parseSimpleCdTarget(`cd ${seg}${meta}whoami`)).toBeNull();
        },
      ),
      { numRuns: 60 },
    );

    fc.assert(
      fc.property(
        fc.stringMatching(/^[a-zA-Z0-9._-]{1,12}$/).filter((seg) => seg !== "." && seg !== ".."),
        (seg) => {
          expect(parseOsc7Cwd(`file://localhost/var/${seg}`)).toBe(`/var/${seg}`);
          expect(parseOsc7Cwd(`file://localhost/var/${seg}%00bad`)).toBeNull();
        },
      ),
      { numRuns: 60 },
    );
  });

  it("PBT-5.2: resolveHistoryScope isolates saved local sessions and returns null scope for RDP", () => {
    fc.assert(
      fc.property(
        fc.stringMatching(/^sess-[a-z0-9]{1,8}$/),
        fc.option(fc.stringMatching(/^prof-[a-z0-9]{1,6}$/), { nil: null }),
        fc.option(fc.stringMatching(/^def-[a-z0-9]{1,6}$/), { nil: null }),
        (savedSessionId, localProfileId, defaultProfileId) => {
          // Saved local session without runtime override MUST use saved_session scope, never local_profile.
          const localSaved = resolveHistoryScope({
            runtimeScopeKind: null,
            runtimeScopeId: null,
            savedSessionId,
            savedSessionType: "local",
            savedSessionLocalProfileId: localProfileId,
            defaultLocalProfileId: defaultProfileId,
          });
          expect(localSaved).toEqual({ scopeKind: "saved_session", scopeId: savedSessionId });

          // RDP without runtime override ALWAYS has null scope.
          const rdp = resolveHistoryScope({
            runtimeScopeKind: null,
            runtimeScopeId: null,
            savedSessionId,
            savedSessionType: "rdp",
            savedSessionLocalProfileId: localProfileId,
            defaultLocalProfileId: defaultProfileId,
          });
          expect(rdp).toEqual({ scopeKind: null, scopeId: null });
        },
      ),
      { numRuns: 80 },
    );
  });

  it("PBT-1.4: createTerminalCursorPresentation never mutates host or refreshes after dispose()", () => {
    vi.useFakeTimers();
    const origRaf = globalThis.requestAnimationFrame;
    const origCancelRaf = globalThis.cancelAnimationFrame;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) =>
      setTimeout(() => cb(0), 16) as unknown as number) as typeof requestAnimationFrame;
    globalThis.cancelAnimationFrame = ((id: number) => clearTimeout(id)) as typeof cancelAnimationFrame;

    try {
      fc.assert(
        fc.property(
          fc.array(fc.constantFrom("begin", "settle", "reset", "tick60", "tick150", "toggleReady"), {
            minLength: 1,
            maxLength: 20,
          }),
          (ops) => {
            const host = document.createElement("div");
            let isReady = true;
            let refreshes = 0;
            const presentation = createTerminalCursorPresentation(
              host,
              () => isReady,
              () => {
                refreshes += 1;
              },
            );

            for (const op of ops) {
              if (op === "begin") presentation.begin();
              else if (op === "settle") presentation.settle();
              else if (op === "reset") presentation.reset();
              else if (op === "tick60") vi.advanceTimersByTime(60);
              else if (op === "tick150") vi.advanceTimersByTime(150);
              else isReady = !isReady;
            }

            presentation.dispose();
            const refreshesAtDispose = refreshes;
            expect(host.classList.contains("zt-cursor-updating")).toBe(false);

            presentation.begin();
            presentation.settle();
            vi.advanceTimersByTime(1000);
            expect(host.classList.contains("zt-cursor-updating")).toBe(false);
            expect(refreshes).toBe(refreshesAtDispose);
          },
        ),
        { numRuns: 60 },
      );
    } finally {
      globalThis.requestAnimationFrame = origRaf;
      globalThis.cancelAnimationFrame = origCancelRaf;
      vi.useRealTimers();
    }
  });

  it("PBT-7.3: resolveContextMenuPosition always stays within viewport bounds and gutter", () => {
    const GUTTER = 8;
    fc.assert(
      fc.property(
        fc.integer({ min: -500, max: 3000 }),
        fc.integer({ min: -500, max: 3000 }),
        fc.integer({ min: 0, max: 800 }),
        fc.integer({ min: 0, max: 800 }),
        fc.integer({ min: 0, max: 2000 }),
        fc.integer({ min: 0, max: 2000 }),
        (x, y, mw, mh, vw, vh) => {
          const pos = resolveContextMenuPosition({
            anchor: { x, y },
            menu: { width: mw, height: mh },
            viewport: { width: vw, height: vh },
          });
          expect(pos.left).toBeGreaterThanOrEqual(GUTTER);
          expect(pos.top).toBeGreaterThanOrEqual(GUTTER);
          if (mw + 2 * GUTTER <= vw) {
            expect(pos.left + mw).toBeLessThanOrEqual(vw - GUTTER);
          } else {
            expect(pos.left).toBe(GUTTER);
          }
          if (mh + 2 * GUTTER <= vh) {
            expect(pos.top + mh).toBeLessThanOrEqual(vh - GUTTER);
          } else {
            expect(pos.top).toBe(GUTTER);
          }
        },
      ),
      { numRuns: 150 },
    );
  });
});
