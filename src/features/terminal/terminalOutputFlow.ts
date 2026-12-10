// Author: Liz
import * as tauriClient from "../../lib/tauriClient";
import { invokeTauri } from "../../lib/tauriClient";

export const TERMINAL_BINARY_FRAME_HEADER_BYTES = 24;
export const TERMINAL_BINARY_FRAME_FLAG_UTF8 = 0x01;
export const TERMINAL_BINARY_FRAME_FLAG_RAW = 0x02;

type TerminalBinaryFrameInput = ArrayBuffer | Uint8Array | number[];

export interface DecodedTerminalBinaryFrame {
  generation: number;
  sequence: number;
  flags: number;
  data: string;
  rawBytes?: Uint8Array;
}

const utf8FrameDecoder = new TextDecoder("utf-8", { fatal: false });

function toUint8Array(raw: TerminalBinaryFrameInput): Uint8Array | null {
  if (raw instanceof Uint8Array) return raw;
  if (raw instanceof ArrayBuffer) return new Uint8Array(raw);
  if (Array.isArray(raw)) return Uint8Array.from(raw);
  return null;
}

function readU64LeSafe(view: DataView, offset: number): number {
  const low = view.getUint32(offset, true);
  const high = view.getUint32(offset + 4, true);
  return high * 0x1_0000_0000 + low;
}

export function decodeTerminalBinaryFrame(raw: TerminalBinaryFrameInput): DecodedTerminalBinaryFrame | null {
  const bytes = toUint8Array(raw);
  if (!bytes || bytes.byteLength < TERMINAL_BINARY_FRAME_HEADER_BYTES) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, TERMINAL_BINARY_FRAME_HEADER_BYTES);
  const generation = readU64LeSafe(view, 0);
  const sequence = readU64LeSafe(view, 8);
  const flags = view.getUint8(16);
  const payload = bytes.subarray(TERMINAL_BINARY_FRAME_HEADER_BYTES);
  if ((flags & TERMINAL_BINARY_FRAME_FLAG_RAW) !== 0) {
    return { generation, sequence, flags, data: "", rawBytes: payload };
  }
  if ((flags & TERMINAL_BINARY_FRAME_FLAG_UTF8) !== 0) {
    return { generation, sequence, flags, data: utf8FrameDecoder.decode(payload) };
  }
  return null;
}

export interface TerminalOutputFlowEvent {
  runtimeSessionId: string;
  generation: number | null | undefined;
  sequence: number | null | undefined;
}

type CompleteTerminalOutputFlowEvent = TerminalOutputFlowEvent & {
  generation: number;
  sequence: number;
};

interface TerminalOutputFlowLease {
  generation: number;
}

interface RenderWaiter {
  generation: number;
  sequence: number;
  resolve: () => void;
}

interface RuntimeRenderState {
  consumers: number;
  renderedThroughByGeneration: Map<number, number>;
  waiters: RenderWaiter[];
}

const leases = new Map<string, number>();
const renderStates = new Map<string, RuntimeRenderState>();
let binaryFrameHandler: ((runtimeSessionId: string, frame: DecodedTerminalBinaryFrame) => void) | null = null;

export function setTerminalBinaryFrameHandler(
  handler: ((runtimeSessionId: string, frame: DecodedTerminalBinaryFrame) => void) | null,
) {
  binaryFrameHandler = handler;
}

export function resetTerminalOutputFlowForTest() {
  leases.clear();
  renderStates.clear();
  binaryFrameHandler = null;
}

export async function openTerminalOutputFlow(runtimeSessionId: string): Promise<() => void> {
  const createChannel = "createTauriChannel" in tauriClient ? tauriClient.createTauriChannel : undefined;
  const channel = binaryFrameHandler && typeof createChannel === "function"
    ? createChannel<TerminalBinaryFrameInput>((raw) => {
      const decoded = decodeTerminalBinaryFrame(raw);
      if (decoded) binaryFrameHandler?.(runtimeSessionId, decoded);
    })
    : undefined;
  const lease = await invokeTauri<TerminalOutputFlowLease>(
    "terminal_output_flow_open",
    channel ? { runtimeSessionId, onOutput: channel } : { runtimeSessionId },
  );
  leases.set(runtimeSessionId, lease.generation);
  let released = false;
  return () => {
    if (released) return;
    released = true;
    if (leases.get(runtimeSessionId) === lease.generation) {
      leases.delete(runtimeSessionId);
      const renderState = renderStates.get(runtimeSessionId);
      if (renderState) {
        resolveAll(renderState);
        renderStates.delete(runtimeSessionId);
      }
      void invokeTauri("terminal_output_flow_close", {
        runtimeSessionId,
        generation: lease.generation,
      }).catch(() => undefined);
    }
  };
}

export function beginTerminalOutputRender(runtimeSessionId: string): () => void {
  const state = renderStateFor(runtimeSessionId);
  state.consumers += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const current = renderStates.get(runtimeSessionId);
    if (current !== state) return;
    state.consumers = Math.max(0, state.consumers - 1);
    if (state.consumers === 0) {
      resolveAll(state);
      renderStates.delete(runtimeSessionId);
    }
  };
}

export function waitForTerminalOutputRender(event: TerminalOutputFlowEvent): Promise<void> {
  if (!isFlowEvent(event)) return Promise.resolve();
  const state = renderStates.get(event.runtimeSessionId);
  if (!state || state.consumers === 0) return Promise.resolve();
  const renderedThrough = state.renderedThroughByGeneration.get(event.generation) ?? 0;
  if (renderedThrough >= event.sequence) return Promise.resolve();
  return new Promise<void>((resolve) => {
    state.waiters.push({
      generation: event.generation,
      sequence: event.sequence,
      resolve,
    });
  });
}

export function markTerminalOutputRendered(event: TerminalOutputFlowEvent) {
  if (!isFlowEvent(event)) return;
  const state = renderStates.get(event.runtimeSessionId);
  if (!state) return;
  const previous = state.renderedThroughByGeneration.get(event.generation) ?? 0;
  if (event.sequence > previous) {
    state.renderedThroughByGeneration.set(event.generation, event.sequence);
  }
  resolveCompleted(state);
}

export async function acknowledgeTerminalOutputFlow(event: TerminalOutputFlowEvent): Promise<void> {
  if (!isFlowEvent(event) || leases.get(event.runtimeSessionId) !== event.generation) return;
  await invokeTauri("terminal_output_flow_ack", {
    runtimeSessionId: event.runtimeSessionId,
    generation: event.generation,
    sequence: event.sequence,
  });
}

function isFlowEvent(event: TerminalOutputFlowEvent): event is CompleteTerminalOutputFlowEvent {
  return Number.isSafeInteger(event.generation)
    && (event.generation ?? 0) > 0
    && Number.isSafeInteger(event.sequence)
    && (event.sequence ?? 0) > 0;
}

function renderStateFor(runtimeSessionId: string): RuntimeRenderState {
  let state = renderStates.get(runtimeSessionId);
  if (!state) {
    state = {
      consumers: 0,
      renderedThroughByGeneration: new Map(),
      waiters: [],
    };
    renderStates.set(runtimeSessionId, state);
  }
  return state;
}

function resolveCompleted(state: RuntimeRenderState) {
  state.waiters = state.waiters.filter((waiter) => {
    const renderedThrough = state.renderedThroughByGeneration.get(waiter.generation) ?? 0;
    if (renderedThrough < waiter.sequence) return true;
    waiter.resolve();
    return false;
  });
}

function resolveAll(state: RuntimeRenderState) {
  const waiters = state.waiters;
  state.waiters = [];
  waiters.forEach((waiter) => waiter.resolve());
}
