// Author: Liz
import { StrictMode, act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CommandCompletionCandidate } from "./terminalStore";

const terminalMock = vi.hoisted(() => {
  interface MockDisposable {
    dispose: ReturnType<typeof vi.fn>;
  }

  interface MockMarker {
    dispose: ReturnType<typeof vi.fn>;
    isDisposed: boolean;
    line: number;
    onDispose: ReturnType<typeof vi.fn>;
  }

  interface MockTerminalInstance {
    attachCustomKeyEventHandler: ReturnType<typeof vi.fn>;
    buffer: {
      active: {
        baseY: number;
        cursorX: number;
        cursorY: number;
        getLine: (line: number) =>
          | {
              getCell: (column: number) =>
                | { getChars: () => string; getWidth: () => number; isFgDefault: () => boolean; isBgDefault: () => boolean; isInverse: () => number }
                | undefined;
              isWrapped: boolean;
              length: number;
              translateToString: () => string;
            }
          | undefined;
        length: number;
        type: "normal" | "alternate";
        viewportY: number;
      };
    };
    clear: ReturnType<typeof vi.fn>;
    refresh: ReturnType<typeof vi.fn>;
    cols: number;
    dataListener?: (value: string) => void;
    binaryListener?: (value: string) => void;
    dispose: ReturnType<typeof vi.fn>;
    focus: ReturnType<typeof vi.fn>;
    getSelection: ReturnType<typeof vi.fn>;
    host?: HTMLElement;
    loadAddon: ReturnType<typeof vi.fn>;
    onData: ReturnType<typeof vi.fn>;
    onBinary: ReturnType<typeof vi.fn>;
    onCursorMove: ReturnType<typeof vi.fn>;
    onRender: ReturnType<typeof vi.fn>;
    onResize: ReturnType<typeof vi.fn>;
    onScroll: ReturnType<typeof vi.fn>;
    onWriteParsed: ReturnType<typeof vi.fn>;
    oscHandler?: (payload: string) => boolean | Promise<boolean>;
    open: ReturnType<typeof vi.fn>;
    options: unknown;
    paste: ReturnType<typeof vi.fn>;
    parser: {
      registerOscHandler: ReturnType<typeof vi.fn>;
    };
    registerDecoration: ReturnType<typeof vi.fn>;
    registerMarker: ReturnType<typeof vi.fn>;
    renderListener?: () => void;
    resizeListener?: (size: { cols: number; rows: number }) => void;
    rows: number;
    selectAll: ReturnType<typeof vi.fn>;
    scrollToBottom: ReturnType<typeof vi.fn>;
    bufferLines: Map<number, string>;
    customKeyEventHandler?: (event: KeyboardEvent) => boolean;
    scrollListener?: () => void;
    write: ReturnType<typeof vi.fn>;
    writeParsedListener?: () => void;
  }

  const disposable = (): MockDisposable => ({ dispose: vi.fn() });
  const instances: MockTerminalInstance[] = [];
  const Terminal = vi.fn(function (this: unknown, options: unknown) {
    const loadAddon = vi.fn();
    const writeParsedListeners = new Set<() => void>();
    const instance: MockTerminalInstance = {
      attachCustomKeyEventHandler: vi.fn((handler: (event: KeyboardEvent) => boolean) => {
        instance.customKeyEventHandler = handler;
      }),
      buffer: {
        active: {
          baseY: 0,
          cursorX: 0,
          cursorY: 5,
          getLine: (line: number) => {
            const text = instance.bufferLines.get(line);
            if (text === undefined) return undefined;
            const characters = Array.from(text);
            return {
              getCell: (column: number) => {
                const character = characters[column];
                if (character === undefined) return undefined;
                return {
                  getChars: () => character,
                  getWidth: () => 1,
                  isFgDefault: () => true,
                  isBgDefault: () => true,
                  isInverse: () => 0,
                };
              },
              isWrapped: false,
              length: characters.length,
              translateToString: () => text,
            };
          },
          length: 10,
          type: "normal",
          viewportY: 0,
        },
      },
      bufferLines: new Map(),
      clear: vi.fn(),
      refresh: vi.fn(),
      cols: 80,
      dispose: vi.fn(),
      focus: vi.fn(),
      getSelection: vi.fn(() => "selected text"),
      loadAddon,
      onData: vi.fn((listener: (value: string) => void) => {
        instance.dataListener = listener;
        return disposable();
      }),
      onBinary: vi.fn((listener: (value: string) => void) => {
        instance.binaryListener = listener;
        return disposable();
      }),
      onCursorMove: vi.fn(() => disposable()),
      onRender: vi.fn((listener: () => void) => {
        instance.renderListener = listener;
        return disposable();
      }),
      onResize: vi.fn((listener: (size: { cols: number; rows: number }) => void) => {
        instance.resizeListener = listener;
        return disposable();
      }),
      onScroll: vi.fn((listener: () => void) => {
        instance.scrollListener = listener;
        return disposable();
      }),
      onWriteParsed: vi.fn((listener: () => void) => {
        writeParsedListeners.add(listener);
        instance.writeParsedListener = () => writeParsedListeners.forEach((callback) => callback());
        return { dispose: vi.fn(() => writeParsedListeners.delete(listener)) };
      }),
      open: vi.fn((container: HTMLElement) => {
        instance.host = container;
        container.getBoundingClientRect = () => ({ width: 800, height: 400 } as DOMRect);
        const terminal = document.createElement("div");
        terminal.className = "terminal xterm";
        terminal.style.lineHeight = "17px";
        terminal.tabIndex = 0;
        terminal.addEventListener("keydown", (event) => {
          instance.customKeyEventHandler?.(event);
        });
        const rows = document.createElement("div");
        rows.className = "xterm-rows";
        for (let rowIndex = 0; rowIndex < 10; rowIndex += 1) {
          const row = document.createElement("div");
          row.style.height = "17px";
          rows.appendChild(row);
        }
        const screen = document.createElement("div");
        screen.className = "xterm-screen";
        screen.appendChild(rows);
        terminal.appendChild(screen);
        container.appendChild(terminal);
      }),
      options,
      paste: vi.fn((data: string) => instance.dataListener?.(data)),
      parser: {
        registerOscHandler: vi.fn((_ident: number, handler: (payload: string) => boolean | Promise<boolean>) => {
          instance.oscHandler = handler;
          return disposable();
        }),
      },
      registerDecoration: vi.fn((decorationOptions: { marker: MockMarker }) => ({
        dispose: vi.fn(),
        marker: decorationOptions.marker,
      })),
      registerMarker: vi.fn((offset = 0) => {
        const marker: MockMarker = {
          dispose: vi.fn(() => {
            marker.isDisposed = true;
          }),
          isDisposed: false,
          line: instance.buffer.active.baseY + instance.buffer.active.cursorY + offset,
          onDispose: vi.fn(() => disposable()),
        };
        return marker;
      }),
      rows: 10,
      selectAll: vi.fn(),
      scrollToBottom: vi.fn(),
      write: vi.fn((_data: string, callback?: () => void) => callback?.()),
    };
    instances.push(instance);
    return instance;
  });
  return { instances, Terminal };
});

const fitAddonMock = vi.hoisted(() => {
  const instances: Array<{ fit: ReturnType<typeof vi.fn> }> = [];
  const FitAddon = vi.fn(function () {
    const instance = { fit: vi.fn() };
    instances.push(instance);
    return instance;
  });
  return { FitAddon, instances };
});

vi.mock("@xterm/xterm", () => ({
  Terminal: terminalMock.Terminal,
}));

vi.mock("@xterm/addon-fit", () => ({
  FitAddon: fitAddonMock.FitAddon,
}));

vi.mock("@xterm/addon-search", () => ({
  SearchAddon: vi.fn(function () {
    return { findNext: vi.fn() };
  }),
}));

vi.mock("@xterm/addon-web-links", () => ({
  WebLinksAddon: vi.fn(function () {
    return {};
  }),
}));

import { XtermPane } from "./XtermPane";

interface TerminalOptions {
  allowProposedApi?: boolean;
  minimumContrastRatio?: number;
  cursorInactiveStyle?: "outline";
  cursorStyle?: "block";
  fontFamily?: string;
  fontSize?: number;
  fontWeight?: number | string;
  theme?: Record<string, string>;
}

function domRect(left: number, top: number, width: number, height: number): DOMRect {
  return {
    bottom: top + height,
    height,
    left,
    right: left + width,
    top,
    width,
    x: left,
    y: top,
    toJSON: () => ({}),
  };
}

function render(ui: ReactElement) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root: Root = createRoot(container);

  act(() => {
    root.render(ui);
  });

  return {
    container,
    rerender(nextUi: ReactElement) {
      act(() => {
        root.render(nextUi);
      });
    },
    unmount() {
      act(() => root.unmount());
      container.remove();
    },
  };
}

async function flushAfterNextPaint() {
  await act(async () => {
    await new Promise<void>((resolve) => {
      if (typeof window.requestAnimationFrame === "function") {
        window.requestAnimationFrame(() => window.setTimeout(resolve, 0));
        return;
      }
      window.setTimeout(resolve, 0);
    });
  });
}

async function flushQueuedTerminalWrites(turns = 8) {
  for (let index = 0; index < turns; index += 1) {
    await act(async () => {
      await new Promise<void>((resolve) => window.setTimeout(resolve, 0));
    });
  }
}

function writtenTerminalText(terminal: (typeof terminalMock.instances)[number]) {
  return terminal.write.mock.calls.map((call) => call[0] as string).join("");
}

function lastWrittenTerminalText(terminal: (typeof terminalMock.instances)[number]) {
  const lastCall = terminal.write.mock.calls[terminal.write.mock.calls.length - 1];
  return lastCall?.[0] as string | undefined;
}

describe("XtermPane", () => {
  beforeEach(() => {
    terminalMock.instances.length = 0;
    terminalMock.Terminal.mockClear();
    fitAddonMock.instances.length = 0;
    fitAddonMock.FitAddon.mockClear();
    delete document.documentElement.dataset.ztTheme;
  });

  it.each([false, true])("routes standalone wheel to cursor movement only for ordinary alternate-screen terminals (Agent=%s)", (applicationMode) => {
    const onInput = vi.fn();
    const view = render(<XtermPane applicationMode={applicationMode} onInput={onInput} />);
    terminalMock.instances[0].buffer.active.type = "alternate";
    const wheel = new WheelEvent("wheel", { bubbles: true, cancelable: true, deltaY: 120 });
    act(() => view.container.querySelector(".xterm-screen")!.dispatchEvent(wheel));
    expect(wheel.defaultPrevented).toBe(!applicationMode);
    if (applicationMode) expect(onInput).not.toHaveBeenCalled();
    else expect(onInput).toHaveBeenCalledExactlyOnceWith("\x1b[B");
    view.unmount();
  });

  it("keeps application redraws together with text colors but without cursor-line backgrounds", () => {
    const view = render(<XtermPane applicationMode followOutput />);
    const terminal = terminalMock.instances[0];
    terminal.bufferLines.set(5, "$ redraw");
    terminal.writeParsedListener?.();
    expect(terminal.registerDecoration).toHaveBeenCalled();
    expect(terminal.registerDecoration.mock.calls.every(([options]) => !options.backgroundColor)).toBe(true);
    expect(terminal.options).toMatchObject({ cursorBlink: false });
    const redraw = `\x1b[?25l\x1b[H${"text ".repeat(2000)}\x1b[?25h`;
    let complete: (() => void) | undefined;
    terminal.write.mockImplementation((_data: string, callback?: () => void) => { complete = callback; });
    const onQueued = vi.fn();
    terminal.scrollToBottom.mockClear();
    view.rerender(<XtermPane applicationMode followOutput liveChunks={[{ data: redraw, serial: 1 }]} onLiveChunksQueued={onQueued} />);
    expect(terminal.write).toHaveBeenCalledExactlyOnceWith(redraw, expect.any(Function));
    expect(terminal.scrollToBottom).not.toHaveBeenCalled();
    act(() => complete?.());
    expect(terminal.scrollToBottom).toHaveBeenCalledTimes(1);
    expect(onQueued).toHaveBeenCalledWith(1);
    view.unmount();
  });

  it("bounds large application writes and preserves their bytes and terminal instance", async () => {
    const view = render(<XtermPane applicationMode followOutput />);
    const terminal = terminalMock.instances[0];
    terminal.scrollToBottom.mockClear();
    const output = `\x1b[?2026h${"x".repeat(140_000)}\x1b[?2026l`;
    const chunks = [{ data: output, serial: 1 }];
    view.rerender(<XtermPane applicationMode followOutput liveChunks={chunks} onInput={vi.fn()} />);
    expect(terminal.scrollToBottom).not.toHaveBeenCalled();
    await flushQueuedTerminalWrites();
    expect(writtenTerminalText(terminal)).toBe(output);
    expect(terminal.write.mock.calls.every(([part]) => part.length <= 65_536)).toBe(true);
    expect(terminal.scrollToBottom).toHaveBeenCalledTimes(1);
    const writes = terminal.write.mock.calls.length;
    view.rerender(<XtermPane applicationMode followOutput liveChunks={chunks} onInput={vi.fn()} />);
    expect(terminalMock.instances).toHaveLength(1);
    expect(terminal.write).toHaveBeenCalledTimes(writes);
    expect(terminal.clear).not.toHaveBeenCalled();
    view.unmount();
  });

  it("pauses follow while reading history and resumes only after scrolling to the bottom", () => {
    const view = render(<XtermPane applicationMode followOutput />);
    const terminal = terminalMock.instances[0];
    terminal.scrollToBottom.mockClear();
    terminal.buffer.active.baseY = 100;
    terminal.buffer.active.viewportY = 30;
    act(() => terminal.scrollListener?.());
    view.rerender(<XtermPane applicationMode followOutput liveChunks={[{serial: 1, data: "new output"}]} />);
    act(() => window.dispatchEvent(new Event("resize")));
    expect(terminal.scrollToBottom).not.toHaveBeenCalled();
    expect(terminal.buffer.active.viewportY).toBe(30);
    terminal.buffer.active.viewportY = 100;
    act(() => terminal.scrollListener?.());
    view.rerender(<XtermPane applicationMode followOutput liveChunks={[{serial: 2, data: "latest"}]} />);
    expect(terminal.scrollToBottom).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("does not resize a hidden terminal and measures it again after it becomes visible", () => {
    const onResize = vi.fn();
    const view = render(<XtermPane applicationMode onResize={onResize} />);
    const terminal = terminalMock.instances[0];
    const fit = fitAddonMock.instances[0].fit;
    fit.mockClear();
    onResize.mockClear();
    terminal.host!.getBoundingClientRect = () => ({width: 0, height: 0} as DOMRect);
    act(() => window.dispatchEvent(new Event("resize")));
    expect(fit).not.toHaveBeenCalled();
    expect(onResize).not.toHaveBeenCalled();
    terminal.host!.getBoundingClientRect = () => ({width: 600, height: 400} as DOMRect);
    act(() => window.dispatchEvent(new Event("resize")));
    expect(fit).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("does not pull history back when the user scrolls during an asynchronous write", () => {
    const view = render(<XtermPane applicationMode followOutput />);
    const terminal = terminalMock.instances[0];
    terminal.scrollToBottom.mockClear();
    let complete: (() => void) | undefined;
    terminal.write.mockImplementation((_data: string, callback?: () => void) => { complete = callback; });
    view.rerender(<XtermPane applicationMode followOutput liveChunks={[{serial:1, data:"pending"}]} />);
    terminal.buffer.active.baseY = 100;
    terminal.buffer.active.viewportY = 20;
    act(() => terminal.scrollListener?.());
    act(() => complete?.());
    expect(terminal.scrollToBottom).not.toHaveBeenCalled();
    view.unmount();
  });

  it("combines already available application fragments without altering cursor controls", () => {
    const view = render(<XtermPane applicationMode />);
    const terminal = terminalMock.instances[0];
    const fragments = ["\x1b[?2026h\x1b[?25l", "\x1b[Hhello", "\x1b[?25h\x1b[?2026l"];
    view.rerender(<XtermPane applicationMode liveChunks={fragments.map((data, i) => ({data, serial:i+1}))} />);
    expect(terminal.write).toHaveBeenCalledExactlyOnceWith(fragments.join(""), expect.any(Function));
    view.unmount();
  });

  it("masks the application cursor before parsing intermediate positions without changing output", () => {
    const view = render(<XtermPane applicationMode />);
    const terminal = terminalMock.instances[0];
    const output = "\x1b[4;1HWorking\x1b[20;3H";
    terminal.write.mockImplementation((data: string, callback?: () => void) => {
      expect(view.container.querySelector(".zt-xterm-application")?.classList.contains("zt-cursor-updating")).toBe(true);
      expect(data).toBe(output);
      callback?.();
    });
    view.rerender(<XtermPane applicationMode liveChunks={[{serial:1,data:output}]} />);
    view.unmount();
  });

  it("initializes xterm with the dige-black ANSI palette without changing font settings", () => {
    const view = render(<XtermPane data="" />);

    const options = terminalMock.instances[0]?.options as TerminalOptions;

    expect(options.allowProposedApi).toBe(true);
    expect(options.minimumContrastRatio).toBe(4.5);
    expect(options.fontSize).toBe(13);
    expect(options.fontWeight).toBe(350);
    expect(options.fontFamily).toContain("Cascadia Mono");
    expect(options.fontFamily).toContain("Microsoft YaHei Mono");
    expect(options.theme).toMatchObject({
      background: "#141414",
      foreground: "#F8F8F2",
      selectionBackground: "#606060",
      selectionForeground: "#F8F8F2",
      cursor: "#F99D46",
      cursorAccent: "#141414",
      black: "#333333",
      red: "#C4265E",
      green: "#86B42B",
      yellow: "#D0A500",
      blue: "#3465A4",
      magenta: "#8C6BC8",
      cyan: "#56ADBC",
      white: "#e3e3dd",
      brightBlack: "#666666",
      brightRed: "#f92672",
      brightGreen: "#A6E22E",
      brightYellow: "#9e862f",
      brightBlue: "#819aff",
      brightMagenta: "#AE81FF",
      brightCyan: "#66D9EF",
      brightWhite: "#f8f8f2",
    });
    expect(options.cursorStyle).toBe("block");
    expect(options.cursorInactiveStyle).toBe("outline");
    expect(terminalMock.instances[0]?.focus).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("initializes xterm with the dige-white ANSI palette when the document theme is light", () => {
    document.documentElement.dataset.ztTheme = "light";
    const view = render(<XtermPane data="" />);

    const options = terminalMock.instances[0]?.options as TerminalOptions;

    expect(options.theme).toMatchObject({
      background: "#fafafa",
      foreground: "#333333",
      selectionBackground: "#c5c5c5",
      selectionForeground: "#333333",
      cursor: "#F99D46",
      cursorAccent: "#141414",
      black: "#272822",
      red: "#dc322f",
      green: "#32CD32",
      yellow: "#FFD700",
      blue: "#3465A4",
      magenta: "#d33682",
      cyan: "#3A96DD",
      white: "#D3D3D3",
      brightBlack: "#333333",
      brightRed: "#ff7882",
      brightGreen: "#3CB371",
      brightYellow: "#D2691E",
      brightBlue: "#80baff",
      brightMagenta: "#d778ff",
      brightCyan: "#78ffff",
      brightWhite: "#708090",
    });

    view.unmount();
    delete document.documentElement.dataset.ztTheme;
  });

  it("does not take focus from an inactive terminal pane", () => {
    const view = render(<XtermPane autoFocus={false} data="" />);

    expect(terminalMock.instances[0]?.focus).not.toHaveBeenCalled();

    view.unmount();
  });

  it("adds WindTerm-style semantic colors to default-colored terminal output", () => {
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    terminal.bufferLines.set(0, "drwx------  5 root root  4096 Jun 30 10:25");
    terminal.buffer.active.cursorY = 0;
    terminal.buffer.active.length = 1;

    act(() => terminal.writeParsedListener?.());

    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ x: 0, width: 1, foregroundColor: "#b267e6", layer: "bottom" }),
    );
    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ x: 4, width: 6, foregroundColor: "#A6E22E", layer: "bottom" }),
    );
    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ x: 12, width: 1, foregroundColor: "#AE81FF", layer: "bottom" }),
    );

    view.unmount();
  });

  it.each(["inverse", "background"])("preserves pasted terminal %s styling and refreshes when styling resets", (style) => {
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    const text = "HF_ENDPOINT=";
    terminal.bufferLines.set(0, text);
    terminal.buffer.active.cursorY = 0;
    terminal.buffer.active.length = 1;
    const originalGetLine = terminal.buffer.active.getLine;
    let protectedStyle = true;
    terminal.buffer.active.getLine = (index) => {
      const line = originalGetLine(index);
      if (!line) return line;
      return {
        ...line,
        getCell: (column) => {
          const cell = line.getCell(column);
          return cell ? {
            ...cell,
            isInverse: () => protectedStyle && style === "inverse" ? 1 : 0,
            isBgDefault: () => !(protectedStyle && style === "background"),
          } : undefined;
        },
      };
    };
    terminal.registerDecoration.mockClear();
    act(() => terminal.writeParsedListener?.());
    if (style === "inverse") {
      expect(terminal.registerDecoration).toHaveBeenCalledWith(expect.objectContaining({
        x: 0, width: text.length, backgroundColor: "#606060", foregroundColor: "#F8F8F2",
      }));
    } else {
      expect(terminal.registerDecoration).not.toHaveBeenCalled();
    }
    const previousDecorations = terminal.registerDecoration.mock.results.map((result) => result.value);
    terminal.registerDecoration.mockClear();

    protectedStyle = false;
    act(() => terminal.writeParsedListener?.());
    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ backgroundColor: "#303030" }),
    );
    for (const decoration of previousDecorations) expect(decoration.dispose).toHaveBeenCalled();
    view.unmount();
  });

  it("uses dige-white semantic colors for local CMD and PowerShell output in the light theme", () => {
    document.documentElement.dataset.ztTheme = "light";
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    terminal.bufferLines.set(0, "C:\\work\\zTerm>dir /a");
    terminal.buffer.active.cursorY = 0;
    terminal.buffer.active.length = 1;

    act(() => terminal.writeParsedListener?.());

    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ x: 0, width: 13, foregroundColor: "#FF8C00", layer: "bottom" }),
    );
    expect(terminal.registerDecoration).toHaveBeenCalledWith(
      expect.objectContaining({ x: 14, width: 3, foregroundColor: "#1E90FF", layer: "bottom" }),
    );

    view.unmount();
    delete document.documentElement.dataset.ztTheme;
  });

  it("uses xterm's default renderer instead of the WebGL renderer to avoid GPU texture artifacts", () => {
    const view = render(<XtermPane data="" />);

    expect(terminalMock.instances[0]?.loadAddon).toHaveBeenCalledTimes(3);

    view.unmount();
  });

  it("clears the xterm host immediately and defers terminal dispose until the next task when unmounting", async () => {
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    const replaceChildrenSpy = vi.spyOn(terminal.host!, "replaceChildren");

    view.unmount();

    expect(replaceChildrenSpy).toHaveBeenCalledTimes(1);
    expect(terminal.dispose).not.toHaveBeenCalled();

    await flushAfterNextPaint();

    expect(terminal.dispose).toHaveBeenCalledTimes(1);
  });

  it("does not render command timestamps or folding controls next to xterm output", async () => {
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    terminal.buffer.active.cursorY = 2;

    await act(async () => {
      terminal.dataListener?.("ls -la\r");
      terminal.buffer.active.cursorY = 6;
      terminal.writeParsedListener?.();
    });

    const rows = Array.from(view.container.querySelectorAll<HTMLElement>(".xterm-rows > div"));

    expect(view.container.querySelector(".zt-terminal-activity-rail")).toBeNull();
    expect(view.container.querySelector('[aria-label*="命令输出"]')).toBeNull();
    expect(view.container.textContent).not.toMatch(/\[\d{2}:\d{2}:\d{2}\]/);
    expect(rows.some((row) => row.dataset.terminalActivityFolded === "true")).toBe(false);
    expect(rows.some((row) => row.style.visibility === "hidden")).toBe(false);

    view.unmount();
  });

  it("writes first connection output without folding or connection time markers", async () => {
    const view = render(<XtermPane data="" />);
    const terminal = terminalMock.instances[0];
    const rows = Array.from(view.container.querySelectorAll<HTMLElement>(".xterm-rows > div"));
    rows[0].textContent = "ubuntu@172.16.41.180's password:";
    rows[8].textContent = "ubuntu@ubuntu:~$";
    terminal.buffer.active.cursorY = 0;

    view.rerender(<XtermPane data={"Welcome to Ubuntu\r\nSystem information\r\nLast login\r\n"} />);
    await act(async () => {
      terminal.buffer.active.cursorY = 8;
      terminal.buffer.active.length = 12;
      terminal.writeParsedListener?.();
    });

    const foldedRows = Array.from(view.container.querySelectorAll<HTMLElement>(".xterm-rows > div")).filter(
      (row) => row.dataset.terminalActivityFolded === "true",
    );

    expect(view.container.querySelector(".zt-terminal-activity-rail")).toBeNull();
    expect(view.container.querySelector('[aria-label*="命令输出"]')).toBeNull();
    expect(view.container.textContent).not.toMatch(/\[\d{2}:\d{2}:\d{2}\]/);
    expect(foldedRows).toHaveLength(0);
    expect(rows[0].style.visibility).not.toBe("hidden");
    expect(rows[8].style.visibility).not.toBe("hidden");
    expect(rows[8].style.transform).not.toContain("translateY");

    view.unmount();
  });

  it("shows a ghost completion and accepts only the missing suffix with Tab", async () => {
    const onInput = vi.fn();
    const onCompletionRequest = vi.fn().mockResolvedValue([
      {
        provider: "system",
        replacement_text: "echo",
        replacement_range: { start: 0, end: 2 },
        score: 0.8,
        source_label: "系统命令",
        suffix: "ho",
      },
    ]);
    const view = render(
      <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
    );
    const terminal = terminalMock.instances[0];
    const pane = view.container.querySelector<HTMLElement>(".zt-xterm-pane")!;
    const screen = view.container.querySelector<HTMLElement>(".xterm-screen")!;
    vi.spyOn(pane, "getBoundingClientRect").mockReturnValue(domRect(0, 0, 820, 200));
    vi.spyOn(screen, "getBoundingClientRect").mockReturnValue(domRect(4, 10, 800, 170));
    terminal.cols = 100;
    terminal.rows = 10;
    terminal.buffer.active.cursorX = 25;
    terminal.buffer.active.cursorY = 2;

    await act(async () => {
      terminal.dataListener?.("ec");
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(onInput).toHaveBeenCalledWith("ec");
    expect(onCompletionRequest).toHaveBeenCalledWith("ec", 2, null);
    const ghost = view.container.querySelector<HTMLElement>(".zt-command-ghost");
    expect(ghost?.style.left).toBe("204px");
    expect(ghost?.style.maxWidth).toBe("600px");
    expect(ghost?.style.top).toBe("44px");

    act(() => {
      terminal.buffer.active.cursorX = 26;
      window.dispatchEvent(new Event("resize"));
    });
    expect(ghost?.style.left).toBe("212px");
    expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("ho");

    await act(async () => {
      terminal.dataListener?.("\t");
      await Promise.resolve();
    });

    expect(onInput).toHaveBeenLastCalledWith("ho");
    expect(view.container.querySelector(".zt-command-ghost")).toBeNull();

    view.unmount();
  });

  it("hides fallback completions over a shell's inline prediction and leaves Tab to the shell", async () => {
    const onInput = vi.fn();
    const onCompletionRequest = vi.fn().mockResolvedValue([{
      provider: "history", replacement_text: "git push", replacement_range: { start: 0, end: 4 },
      score: 1, source_label: "history", suffix: "push",
    }]);
    const view = render(<XtermPane data="" onInput={onInput} onCompletionRequest={onCompletionRequest} />);
    const terminal = terminalMock.instances[0];
    const prefix = "PS E:\\github\\Kerminal> git ";
    terminal.buffer.active.cursorX = prefix.length;
    terminal.bufferLines.set(5, prefix);
    await act(async () => {
      terminal.dataListener?.("git ");
      await Promise.resolve();
      await Promise.resolve();
    });
    const ghost = view.container.querySelector<HTMLElement>(".zt-command-ghost")!;
    expect(ghost.hidden).toBe(false);

    // PSReadLine paints a prediction, then returns the cursor before it.
    act(() => {
      terminal.bufferLines.set(5, `${prefix}pull`);
      terminal.writeParsedListener?.();
    });
    expect(ghost.hidden).toBe(true);
    act(() => {
      terminal.bufferLines.set(5, prefix);
      terminal.writeParsedListener?.();
    });
    expect(ghost.hidden).toBe(false);
    act(() => {
      terminal.bufferLines.set(5, `${prefix}pull`);
      terminal.writeParsedListener?.();
      terminal.dataListener?.("\t");
    });
    expect(onInput).toHaveBeenLastCalledWith("\t");
    expect(onInput).not.toHaveBeenCalledWith("push");
    view.unmount();
  });

  it("does not revive a pending completion after the command has been submitted", async () => {
    let resolveCompletion!: (value: CommandCompletionCandidate[]) => void;
    const onCompletionRequest = vi.fn(() => new Promise<CommandCompletionCandidate[]>((resolve) => { resolveCompletion = resolve; }));
    const view = render(<XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={vi.fn()} />);
    const terminal = terminalMock.instances[0];
    await act(async () => { terminal.dataListener?.("git "); });
    await act(async () => { terminal.dataListener?.("\r"); });
    await act(async () => {
      resolveCompletion([{
        provider: "history", replacement_text: "git pull", replacement_range: { start: 0, end: 4 },
        score: 1, source_label: "history", suffix: "pull",
      }]);
      await Promise.resolve();
    });
    expect(view.container.querySelector(".zt-command-ghost")).toBeNull();
    view.unmount();
  });

  it("retains every input chunk when completion tracking receives input in the same render batch", async () => {
    const onCompletionRequest = vi.fn().mockResolvedValue([]);
    const view = render(<XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={vi.fn()} />);
    const terminal = terminalMock.instances[0];
    await act(async () => {
      terminal.dataListener?.("ec");
      terminal.dataListener?.("ho");
      await Promise.resolve();
    });
    expect(onCompletionRequest).toHaveBeenLastCalledWith("echo", 4, null);
    view.unmount();
  });

  it("suppresses terminal-generated input while replaying existing output", async () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" streamId="runtime-1" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementationOnce(() => undefined);

    view.rerender(<XtermPane data={"existing output\x1b[6n"} streamId="runtime-1" onInput={onInput} />);

    await act(async () => {
      terminal.dataListener?.("\x1b[12;40R");
      terminal.binaryListener?.("\x1b[M \x90\x30");
      await Promise.resolve();
    });

    expect(onInput).not.toHaveBeenCalled();

    view.unmount();
  });

  it("forwards legacy mouse reports as bytes without completion or shell input processing", async () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    const report = "\x1b[M \x90\xff";
    await act(async () => { terminal.binaryListener?.(report); });
    expect(onInput).toHaveBeenCalledWith(report, { source: "terminal_response", encoding: "binary" });
    const subscription = terminal.onBinary.mock.results[0].value;
    view.unmount();
    expect(subscription.dispose).toHaveBeenCalledOnce();
  });

  it("allows an initial live terminal status query to generate a CPR response", async () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" streamId="runtime-1" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementationOnce((_data: string, callback?: () => void) => {
      terminal.dataListener?.("\x1b[1;1R");
      callback?.();
    });

    view.rerender(<XtermPane data={"\x1b[6n"} streamId="runtime-1" onInput={onInput} />);

    expect(onInput).toHaveBeenCalledWith("\x1b[1;1R", { source: "terminal_response" });
    view.unmount();
  });

  it("replays an initial terminal status query after StrictMode remounts the terminal effect", () => {
    const view = render(
      <StrictMode>
        <XtermPane
          data={"\x1b[6n"}
          liveData={"\x1b[6n"}
          liveSerial={1}
          replayKey={1}
          streamId="runtime-1"
        />
      </StrictMode>,
    );

    expect(terminalMock.instances.length).toBeGreaterThanOrEqual(2);
    const remountedTerminal = terminalMock.instances[terminalMock.instances.length - 1];
    expect(remountedTerminal?.write.mock.calls.some((call) => call[0] === "\x1b[6n")).toBe(true);
    view.unmount();
  });

  it("allows live replay that only contains a terminal status query to generate a CPR response", async () => {
    const onInput = vi.fn();
    const view = render(
      <XtermPane
        data=""
        liveData={null}
        liveSerial={null}
        replayKey={0}
        streamId="runtime-1"
        onInput={onInput}
      />,
    );
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementation((data: string, callback?: () => void) => {
      if (data === "\x1b[6n") {
        terminal.dataListener?.("\x1b[1;1R");
      }
      callback?.();
    });

    view.rerender(
      <XtermPane
        data={"\x1b[6n"}
        liveData={null}
        liveSerial={null}
        replayKey={1}
        streamId="runtime-1"
        onInput={onInput}
      />,
    );

    await act(async () => {
      terminal.dataListener?.("e");
      await Promise.resolve();
    });

    expect(onInput).toHaveBeenCalledWith("\x1b[1;1R", { source: "terminal_response" });
    expect(onInput).toHaveBeenCalledWith("e");
    view.unmount();
  });

  it("allows an initial local shell handshake with cursor controls to generate a CPR response", () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" streamId="runtime-1" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementationOnce((data: string, callback?: () => void) => {
      if (data.includes("\x1b[6n")) {
        terminal.dataListener?.("\x1b[1;1R");
      }
      callback?.();
    });

    view.rerender(<XtermPane data={"\x1b[?25l\x1b[6n"} streamId="runtime-1" onInput={onInput} />);

    expect(onInput).toHaveBeenCalledWith("\x1b[1;1R", { source: "terminal_response" });
    view.unmount();
  });

  it("allows a new stream status query to generate CPR after a pending suppressed replay", () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" streamId="runtime-old" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementationOnce(() => undefined);

    view.rerender(<XtermPane data={"previous output\x1b[6n"} streamId="runtime-old" onInput={onInput} />);
    expect(onInput).not.toHaveBeenCalled();

    terminal.write.mockImplementationOnce((data: string, callback?: () => void) => {
      if (data.includes("\x1b[6n")) {
        terminal.dataListener?.("\x1b[1;1R");
      }
      callback?.();
    });
    view.rerender(<XtermPane data={"\x1b[?25l\x1b[6n"} streamId="runtime-new" onInput={onInput} />);

    expect(onInput).toHaveBeenCalledWith("\x1b[1;1R", { source: "terminal_response" });
    view.unmount();
  });

  it("limits replayed output and strips terminal status queries that would regenerate input", async () => {
    const replay = `${"a".repeat(120_000)}\x1b[6nTAIL`;
    const view = render(<XtermPane data={replay} streamId="runtime-1" />);
    const terminal = terminalMock.instances[0];

    await flushQueuedTerminalWrites();

    const written = writtenTerminalText(terminal);
    expect(written.length).toBeLessThan(replay.length);
    expect(written.length).toBeLessThanOrEqual(16_004);
    expect(written).not.toContain("\x1b[6n");
    expect(written.endsWith("TAIL")).toBe(true);

    view.rerender(<XtermPane data={`${replay}x`} streamId="runtime-1" />);

    expect(lastWrittenTerminalText(terminal)).toBe("x");
    view.unmount();
  });

  it("clears and replays the current runtime tail when switching terminal streams", async () => {
    const view = render(<XtermPane data={"old output"} streamId="runtime-old" />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockClear();
    terminal.clear.mockClear();

    view.rerender(<XtermPane data={`${"n".repeat(20_000)}new output`} streamId="runtime-new" />);

    expect(terminal.clear).toHaveBeenCalledTimes(1);
    await flushQueuedTerminalWrites();

    const written = writtenTerminalText(terminal);
    expect(written.length).toBeLessThanOrEqual(16_010);
    expect(written.endsWith("new output")).toBe(true);
    view.unmount();
  });

  it("does not duplicate the live chunk already included in a replay", () => {
    const view = render(
      <XtermPane
        data="hello chunk"
        liveData=" chunk"
        liveSerial={1}
        replayKey={1}
        streamId="runtime-1"
      />,
    );
    const terminal = terminalMock.instances[0];

    expect(terminal.write).toHaveBeenCalledTimes(1);
    expect(terminal.write.mock.calls[0][0]).toBe("hello chunk");

    view.rerender(
      <XtermPane
        data="hello chunk"
        liveData=" next"
        liveSerial={2}
        replayKey={1}
        streamId="runtime-1"
      />,
    );

    expect(terminal.write).toHaveBeenCalledTimes(2);
    expect(terminal.write.mock.calls[1][0]).toBe(" next");
    view.unmount();
  });

  it("queues every live chunk received in one React update in serial order", () => {
    const onLiveChunksQueued = vi.fn();
    const view = render(
      <XtermPane
        data=""
        liveChunks={[
          { serial: 1, data: "first" },
          { serial: 2, data: "second" },
        ]}
        onLiveChunksQueued={onLiveChunksQueued}
        streamId="runtime-1"
      />,
    );
    const terminal = terminalMock.instances[0];

    expect(terminal.write.mock.calls.map(([data]) => data)).toEqual(["first", "second"]);
    expect(onLiveChunksQueued).toHaveBeenCalledWith(2);
    view.unmount();
  });

  it("uses replay once when it already includes every queued live chunk", () => {
    const onLiveChunksQueued = vi.fn();
    const view = render(
      <XtermPane
        data="before-firstsecond"
        liveChunks={[
          { serial: 1, data: "first" },
          { serial: 2, data: "second" },
        ]}
        onLiveChunksQueued={onLiveChunksQueued}
        streamId="runtime-1"
      />,
    );
    const terminal = terminalMock.instances[0];

    expect(terminal.write.mock.calls.map(([data]) => data)).toEqual(["before-firstsecond"]);
    expect(onLiveChunksQueued).toHaveBeenCalledWith(2);
    view.unmount();
  });

  it("resets the queued live serial when switching terminal streams", () => {
    const onLiveChunksQueued = vi.fn();
    const view = render(
      <XtermPane
        data=""
        liveChunks={[{ serial: 8, data: "old" }]}
        onLiveChunksQueued={onLiveChunksQueued}
        streamId="runtime-old"
      />,
    );
    const terminal = terminalMock.instances[0];
    terminal.write.mockClear();

    view.rerender(
      <XtermPane
        data=""
        liveChunks={[{ serial: 1, data: "new" }]}
        onLiveChunksQueued={onLiveChunksQueued}
        streamId="runtime-new"
      />,
    );

    expect(terminal.write.mock.calls.map(([data]) => data)).toEqual(["new"]);
    expect(onLiveChunksQueued).toHaveBeenLastCalledWith(1);
    view.unmount();
  });

  it("does not mark a live chunk as processed before delayed replay data writes", () => {
    const view = render(
      <XtermPane data="" liveData={"PS C:\\terminalLayout> "} liveSerial={1} replayKey={0} streamId="runtime-1" />,
    );
    const terminal = terminalMock.instances[0];

    expect(terminal.write).toHaveBeenCalledTimes(1);
    expect(terminal.write.mock.calls[0][0]).toBe("PS C:\\terminalLayout> ");

    view.rerender(
      <XtermPane
        data={"PS C:\\terminalLayout> "}
        liveData={"PS C:\\terminalLayout> "}
        liveSerial={1}
        replayKey={1}
        streamId="runtime-1"
      />,
    );

    expect(terminal.write).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("passes live xterm cursor position reports through because remote terminal apps depend on them", async () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" onInput={onInput} />);
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("\x1b[12;40R");
      terminal.dataListener?.("R");
      await Promise.resolve();
    });

    expect(onInput).toHaveBeenCalledTimes(2);
    expect(onInput).toHaveBeenNthCalledWith(1, "\x1b[12;40R", { source: "terminal_response" });
    expect(onInput).toHaveBeenNthCalledWith(2, "R");

    view.unmount();
  });

  it("forwards resize events only when terminal dimensions change", async () => {
    const onResize = vi.fn();
    const view = render(<XtermPane data="" onResize={onResize} />);
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.resizeListener?.({ cols: 120, rows: 32 });
      terminal.resizeListener?.({ cols: 120, rows: 32 });
      terminal.resizeListener?.({ cols: 121, rows: 32 });
      await Promise.resolve();
    });

    expect(onResize).toHaveBeenCalledTimes(3);
    expect(onResize).toHaveBeenNthCalledWith(1, terminal.cols, terminal.rows);
    expect(onResize).toHaveBeenNthCalledWith(2, 120, 32);
    expect(onResize).toHaveBeenNthCalledWith(3, 121, 32);

    view.unmount();
  });

  it("hides ghost completion with Escape without sending input", async () => {
    const onInput = vi.fn();
    const onCompletionRequest = vi.fn().mockResolvedValue([
      {
        provider: "history",
        replacement_text: "git status",
        replacement_range: { start: 0, end: 3 },
        score: 0.9,
        source_label: "当前会话历史",
        suffix: " status",
      },
    ]);
    const view = render(
      <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
    );
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("git");
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe(" status");

    await act(async () => {
      terminal.dataListener?.("\x1b");
      await Promise.resolve();
    });

    expect(onInput).toHaveBeenCalledTimes(1);
    expect(onInput).toHaveBeenCalledWith("git");
    expect(view.container.querySelector(".zt-command-ghost")).toBeNull();

    view.unmount();
  });

  it("resets completion input after Ctrl+C before requesting the next prefix", async () => {
    const onCompletionRequest = vi.fn().mockResolvedValue([]);
    const view = render(<XtermPane data="" onCompletionRequest={onCompletionRequest} />);
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("git");
      await Promise.resolve();
      await Promise.resolve();
      terminal.dataListener?.("\x03");
      await Promise.resolve();
      terminal.dataListener?.("ec");
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(onCompletionRequest).toHaveBeenLastCalledWith("ec", 2, null);

    view.unmount();
  });

  it("shows terminal context actions in two groups and dispatches local operations", async () => {
    const onDisconnect = vi.fn();
    const onInput = vi.fn();
    const onReconnect = vi.fn();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const readText = vi.fn().mockResolvedValue("pasted text");
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText, readText },
    });
    vi.spyOn(window, "prompt").mockReturnValue("error");
    const view = render(
      <XtermPane data="" onDisconnect={onDisconnect} onInput={onInput} onReconnect={onReconnect} />,
    );
    async function openMenu() {
      await act(async () => {
        view.container.querySelector(".zt-xterm-pane")?.dispatchEvent(
          new MouseEvent("contextmenu", { bubbles: true, clientX: 12, clientY: 18 }),
        );
        await Promise.resolve();
      });
    }

    await openMenu();

    const menuItems = Array.from(view.container.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent?.trim());
    expect(menuItems).toEqual(["复制", "粘贴", "清屏", "搜索", "重新连接", "断开连接"]);
    expect(view.container.querySelector('[role="separator"]')).not.toBeNull();

    await act(async () => {
      (view.container.querySelector('[role="menuitem"]') as HTMLButtonElement).click();
      await Promise.resolve();
    });
    expect(writeText).toHaveBeenCalledWith("selected text");

    await openMenu();
    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[1] as HTMLButtonElement).click();
      await Promise.resolve();
    });
    expect(terminalMock.instances[0].paste).toHaveBeenCalledWith("pasted text");
    expect(onInput).toHaveBeenCalledWith("pasted text");

    await openMenu();
    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[2] as HTMLButtonElement).click();
    });
    expect(terminalMock.instances[0].clear).toHaveBeenCalled();

    await openMenu();
    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[4] as HTMLButtonElement).click();
    });
    await openMenu();
    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[5] as HTMLButtonElement).click();
    });

    expect(onReconnect).toHaveBeenCalledTimes(1);
    expect(onDisconnect).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("does not truncate a serialized screen replay", async () => {
    const replay = `${"a".repeat(20_000)}TAIL`;
    const view = render(<XtermPane data={replay} replayKind="screen" streamId="runtime-1" />);
    const terminal = terminalMock.instances[0];

    await flushQueuedTerminalWrites();

    expect(writtenTerminalText(terminal)).toBe(replay);
    view.unmount();
  });

  it("uses the initial cwd and lets a trusted OSC 7 file URL replace it", async () => {
    const onCompletionRequest = vi.fn().mockResolvedValue([]);
    const view = render(
      <XtermPane
        data=""
        initialCwd="/srv/initial"
        onCompletionRequest={onCompletionRequest}
      />,
    );
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("ls a");
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onCompletionRequest).toHaveBeenLastCalledWith("ls a", 4, "/srv/initial");

    await act(async () => {
      await terminal.oscHandler?.("file://remote/srv/My%20Files");
      terminal.dataListener?.("b");
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onCompletionRequest).toHaveBeenLastCalledWith("ls ab", 5, "/srv/My Files");

    view.unmount();
  });

  it("updates cwd only after the resolver validates a literal cd target", async () => {
    const onCompletionRequest = vi.fn().mockResolvedValue([]);
    const onCwdResolve = vi
      .fn()
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce("/srv/logs");
    const view = render(
      <XtermPane
        data=""
        initialCwd="/srv"
        onCompletionRequest={onCompletionRequest}
        onCwdResolve={onCwdResolve}
      />,
    );
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("cd missing\r");
      await Promise.resolve();
      terminal.dataListener?.("ls a");
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onCwdResolve).toHaveBeenNthCalledWith(1, "/srv", "missing");
    expect(onCompletionRequest).toHaveBeenLastCalledWith("ls a", 4, "/srv");

    await act(async () => {
      terminal.dataListener?.("\x03");
      await Promise.resolve();
    });
    await act(async () => {
      terminal.dataListener?.("cd logs\r");
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      terminal.dataListener?.("ls b");
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onCwdResolve).toHaveBeenNthCalledWith(2, "/srv", "logs");
    expect(onCompletionRequest).toHaveBeenLastCalledWith("ls b", 4, "/srv/logs");

    view.unmount();
  });

  it("does not resolve cwd from a multi-command paste", async () => {
    const onCwdResolve = vi.fn().mockResolvedValue("/srv/foo");
    const view = render(<XtermPane data="" onCwdResolve={onCwdResolve} />);
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("cd foo\rcd bar\r");
      await Promise.resolve();
    });

    expect(onCwdResolve).not.toHaveBeenCalled();
    view.unmount();
  });

  it("invalidates an in-flight cwd resolution after later user input", async () => {
    let finishResolution: ((cwd: string | null) => void) | null = null;
    const onCwdResolve = vi.fn(
      () =>
        new Promise<string | null>((resolve) => {
          finishResolution = resolve;
        }),
    );
    const onCompletionRequest = vi.fn().mockResolvedValue([]);
    const view = render(
      <XtermPane
        data=""
        initialCwd="/srv"
        onCompletionRequest={onCompletionRequest}
        onCwdResolve={onCwdResolve}
      />,
    );
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("cd logs\r");
      await Promise.resolve();
    });
    await act(async () => {
      terminal.dataListener?.("\x03");
      finishResolution?.("/srv/logs");
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      terminal.dataListener?.("ls a");
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(onCompletionRequest).toHaveBeenLastCalledWith("ls a", 4, "/srv");
    view.unmount();
  });

  it("shows only the missing path text while Tab safely rewrites a spaced path", async () => {
    const onInput = vi.fn();
    const onCompletionRequest = vi.fn().mockResolvedValue([
      {
        provider: "path",
        replacement_text: "cp 'My Files'",
        replacement_range: { start: 3, end: 5 },
        score: 0.95,
        source_label: "远端路径",
        suffix: " Files",
      },
    ]);
    const view = render(
      <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
    );
    const terminal = terminalMock.instances[0];

    await act(async () => {
      terminal.dataListener?.("cp My");
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe(" Files");

    await act(async () => {
      terminal.dataListener?.("\t");
      await Promise.resolve();
    });
    expect(onInput).toHaveBeenLastCalledWith("\x7f\x7f'My Files'");

    view.unmount();
  });

  it("marks input generated while parsing live output as a terminal response", () => {
    const onInput = vi.fn();
    const view = render(<XtermPane data="" streamId="runtime-1" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    terminal.write.mockImplementationOnce((_data: string, callback?: () => void) => {
      terminal.dataListener?.("\u001b[12;40R");
      callback?.();
    });

    view.rerender(
      <XtermPane
        data=""
        liveData={"\u001b[6n"}
        liveSerial={1}
        streamId="runtime-1"
        onInput={onInput}
      />,
    );

    expect(onInput).toHaveBeenCalledWith("\u001b[12;40R", { source: "terminal_response" });
    view.unmount();
  });

  it("selects all terminal content with ctrl+a", async () => {
    const view = render(<XtermPane data="" />);
    const event = new KeyboardEvent("keydown", { key: "a", ctrlKey: true, bubbles: true, cancelable: true });
    const terminal = terminalMock.instances[0];

    expect(terminal.customKeyEventHandler?.(event)).toBe(false);
    expect(terminal.selectAll).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("captures real ctrl+v and paste DOM events without allowing duplicate or raw input", async () => {
    const onInput = vi.fn();
    const rawText = "\ufeff你好\t\x1b[31mtext\x1b[0m\u202e\x00";
    const readText = vi.fn().mockResolvedValue(rawText);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { readText, writeText: vi.fn() },
    });
    const view = render(<XtermPane data="" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    const terminalElement = view.container.querySelector<HTMLElement>(".terminal.xterm");
    const keydown = new KeyboardEvent("keydown", {
      key: "v",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    const repeatedKeydown = new KeyboardEvent("keydown", {
      key: "v",
      ctrlKey: true,
      repeat: true,
      bubbles: true,
      cancelable: true,
    });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: { getData: vi.fn(() => rawText) },
    });
    const bubbledKeydown = vi.fn();
    const nativeTerminalPaste = vi.fn();
    document.addEventListener("keydown", bubbledKeydown);
    terminalElement?.addEventListener("paste", nativeTerminalPaste);

    await act(async () => {
      terminalElement?.dispatchEvent(keydown);
      terminalElement?.dispatchEvent(paste);
      terminalElement?.dispatchEvent(repeatedKeydown);
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(keydown.defaultPrevented).toBe(true);
    expect(paste.defaultPrevented).toBe(true);
    expect(bubbledKeydown).not.toHaveBeenCalled();
    expect(nativeTerminalPaste).not.toHaveBeenCalled();
    expect(readText).toHaveBeenCalledTimes(1);
    expect(terminal.paste).toHaveBeenCalledTimes(1);
    expect(terminal.paste).toHaveBeenCalledWith("你好\ttext");
    expect(onInput).toHaveBeenCalledTimes(1);
    expect(onInput).toHaveBeenCalledWith("你好\ttext");
    expect(onInput).not.toHaveBeenCalledWith(rawText);
    document.removeEventListener("keydown", bubbledKeydown);
    view.unmount();
  });

  it("reports clipboard failure without sending terminal input", async () => {
    const onInput = vi.fn();
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
    const view = render(<XtermPane data="" onInput={onInput} />);
    await act(async () => {
      terminalMock.instances[0].attachCustomKeyEventHandler.mock.calls[0][0]({
        key: "v", type: "keydown", ctrlKey: true, preventDefault: vi.fn(), stopPropagation: vi.fn(),
      });
      await Promise.resolve();
    });
    expect(view.container.textContent).toContain("无法读取剪贴板");
    expect(onInput).not.toHaveBeenCalled();
    view.unmount();
  });

  it("captures a standalone DOM paste before xterm and sends sanitized text once", async () => {
    const onInput = vi.fn();
    const rawText = "echo \x1b[32mgreen\x1b[0m\x00\r\n";
    const view = render(<XtermPane data="" onInput={onInput} />);
    const terminal = terminalMock.instances[0];
    const terminalElement = view.container.querySelector<HTMLElement>(".terminal.xterm");
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", {
      value: { getData: vi.fn(() => rawText) },
    });
    const nativeTerminalPaste = vi.fn();
    terminalElement?.addEventListener("paste", nativeTerminalPaste);

    await act(async () => {
      terminalElement?.dispatchEvent(paste);
      await Promise.resolve();
    });

    expect(paste.defaultPrevented).toBe(true);
    expect(nativeTerminalPaste).not.toHaveBeenCalled();
    expect(terminal.paste).toHaveBeenCalledTimes(1);
    expect(terminal.paste).toHaveBeenCalledWith("echo green\r\n");
    expect(onInput).toHaveBeenCalledTimes(1);
    expect(onInput).toHaveBeenCalledWith("echo green\r\n");
    expect(onInput).not.toHaveBeenCalledWith(rawText);
    view.unmount();
  });

  it("subscribes to xterm resize events before the initial fit so the PTY receives the measured size", () => {
    const onResize = vi.fn();
    const view = render(<XtermPane data="" onResize={onResize} />);
    const terminal = terminalMock.instances[0];
    const fitAddon = fitAddonMock.instances[0];

    expect(terminal.onResize).toHaveBeenCalledTimes(1);
    expect(fitAddon.fit).toHaveBeenCalledTimes(1);
    expect(terminal.onResize.mock.invocationCallOrder[0]).toBeLessThan(
      fitAddon.fit.mock.invocationCallOrder[0],
    );
    expect(onResize).toHaveBeenCalledTimes(1);
    expect(onResize).toHaveBeenCalledWith(terminal.cols, terminal.rows);

    view.unmount();
  });

  it("shows only edit and search actions when connection actions are unavailable", async () => {
    const view = render(<XtermPane data="" />);

    await act(async () => {
      view.container.querySelector(".zt-xterm-pane")?.dispatchEvent(
        new MouseEvent("contextmenu", { bubbles: true, clientX: 12, clientY: 18 }),
      );
      await Promise.resolve();
    });

    const menuItems = Array.from(view.container.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent?.trim());
    expect(menuItems).toEqual(["复制", "粘贴", "清屏", "搜索"]);
    expect(view.container.querySelector('[role="separator"]')).toBeNull();

    view.unmount();
  });

  it("shows separated CLI lifecycle actions without clear or search", async () => {
    const onCloseTerminal = vi.fn();
    const onRestart = vi.fn();
    const view = render(
      <XtermPane
        contextMenuClearEnabled={false}
        contextMenuSearchEnabled={false}
        data=""
        onCloseTerminal={onCloseTerminal}
        onRestart={onRestart}
      />,
    );

    async function openMenu() {
      await act(async () => {
        view.container.querySelector(".zt-xterm-pane")?.dispatchEvent(
          new MouseEvent("contextmenu", { bubbles: true, clientX: 12, clientY: 18 }),
        );
        await Promise.resolve();
      });
    }

    await openMenu();
    expect(Array.from(view.container.querySelectorAll('[role="menuitem"]')).map((item) => item.textContent?.trim())).toEqual([
      "复制",
      "粘贴",
      "重启 CLI",
      "关闭 CLI",
    ]);
    expect(view.container.querySelectorAll('[role="separator"]')).toHaveLength(1);

    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[2] as HTMLButtonElement).click();
    });
    expect(onRestart).toHaveBeenCalledTimes(1);

    await openMenu();
    await act(async () => {
      (Array.from(view.container.querySelectorAll('[role="menuitem"]'))[3] as HTMLButtonElement).click();
    });
    expect(onCloseTerminal).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it("prevents the default context menu without rendering actions when disabled", async () => {
    const view = render(<XtermPane contextMenuEnabled={false} data="" />);
    const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 12, clientY: 18 });

    await act(async () => {
      view.container.querySelector(".zt-xterm-pane")?.dispatchEvent(event);
    });

    expect(event.defaultPrevented).toBe(true);
    expect(view.container.querySelector('[role="menu"]')).toBeNull();
    view.unmount();
  });
});

it("follows Agent output only after xterm parses it and follows a resize", () => {
  const view = render(<XtermPane followOutput data="" />);
  const terminal = terminalMock.instances.at(-1)!;
  let parsed: (() => void) | undefined;
  terminal.write.mockImplementation((_data: string, callback?: () => void) => { parsed = callback; });
  terminal.scrollToBottom.mockClear();
  view.rerender(<XtermPane followOutput data="new output" />);
  expect(terminal.scrollToBottom).not.toHaveBeenCalled();
  act(() => parsed?.());
  expect(terminal.scrollToBottom).toHaveBeenCalledTimes(1);
  act(() => window.dispatchEvent(new Event("resize")));
  expect(terminal.scrollToBottom).toHaveBeenCalledTimes(2);
  view.unmount();
});

it("does not force ordinary terminal output to the bottom", () => {
  const view = render(<XtermPane data="output" />);
  const terminal = terminalMock.instances.at(-1)!;
  act(() => window.dispatchEvent(new Event("resize")));
  expect(terminal.scrollToBottom).not.toHaveBeenCalled();
  view.unmount();
});

it.each([" ", "d", "\b", "\r", "\x1b[D"])("preserves a new live fragment %j matching an old replay suffix", (fragment) => {
  const snapshot = "prompt> " + fragment;
  const view = render(<XtermPane data={snapshot} liveChunks={[]} streamId="runtime-1" />);
  const terminal = terminalMock.instances.at(-1)!;
  terminal.write.mockClear();
  view.rerender(<XtermPane data={snapshot} liveChunks={[{serial: 1, data: "df"}]} streamId="runtime-1" />);
  view.rerender(<XtermPane data={snapshot} liveChunks={[{serial: 2, data: fragment}]} streamId="runtime-1" />);
  view.rerender(<XtermPane data={snapshot} liveChunks={[{serial: 3, data: "-h"}]} streamId="runtime-1" />);
  expect(terminal.write.mock.calls.map(([data]) => data)).toEqual(["df", fragment, "-h"]);
  view.unmount();
});

it("renders Backspace correction consistently with the emitted echo bytes", async () => {
  const erase = "\b \b";
  const snapshot = "prompt>  " + erase;
  const view = render(<XtermPane data={snapshot} liveChunks={[]} streamId="runtime-1" />);
  const terminal = terminalMock.instances.at(-1)!;
  const fragments = ["dd", erase, "f", " ", "-h"];
  for (const [index, data] of fragments.entries()) {
    view.rerender(<XtermPane data={snapshot} liveChunks={[{serial:index+1, data}]} streamId="runtime-1" />);
  }
  const actual = await vi.importActual<typeof import("@xterm/xterm")>("@xterm/xterm");
  const screen = new actual.Terminal({cols:80, rows:10});
  try {
    for (const [data] of terminal.write.mock.calls) {
      await new Promise<void>(resolve => screen.write(data, resolve));
    }
    expect(screen.buffer.active.getLine(0)?.translateToString(true)).toBe("prompt> df -h");
    expect(screen.buffer.active.cursorX).toBe("prompt> df -h".length);
  } finally {
    screen.dispose();
    view.unmount();
  }
});

it("accepts multi-word history ghost with RightArrow while leaving Tab for remote shell completion", async () => {
  const onInput = vi.fn();
  const onCompletionRequest = vi.fn().mockResolvedValue([
    {
      provider: "history",
      replacement_text: "git checkout main",
      replacement_range: { start: 0, end: 6 },
      score: 0.9,
      source_label: "当前会话历史",
      suffix: "eckout main",
    },
  ]);
  const view = render(
    <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
  );
  const terminal = terminalMock.instances.at(-1)!;

  await act(async () => {
    terminal.dataListener?.("git ch");
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("eckout main");

  // Tab passes through to remote shell instead of hijacking with multi-word history.
  await act(async () => {
    terminal.dataListener?.("\t");
    await Promise.resolve();
  });
  expect(onInput).toHaveBeenLastCalledWith("\t");
  expect(view.container.querySelector(".zt-command-ghost")).toBeNull();

  // New line resumes tracking; RightArrow accepts the multi-word history prediction.
  await act(async () => {
    terminal.dataListener?.("\r");
    await Promise.resolve();
  });
  await act(async () => {
    terminal.dataListener?.("git ch");
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("eckout main");

  await act(async () => {
    terminal.dataListener?.("\x1b[C");
    await Promise.resolve();
  });
  expect(onInput).toHaveBeenLastCalledWith("eckout main");
  expect(view.container.querySelector(".zt-command-ghost")).toBeNull();
  view.unmount();
});

it("cycles multiple ghost candidates with Alt+] and Alt+[ without adding a popup", async () => {
  const onInput = vi.fn();
  const onCompletionRequest = vi.fn().mockResolvedValue([
    {
      provider: "path",
      replacement_text: "cd /etc/nginx/",
      replacement_range: { start: 3, end: 9 },
      score: 0.92,
      source_label: "远端路径",
      suffix: "ginx/",
    },
    {
      provider: "path",
      replacement_text: "cd /etc/netplan/",
      replacement_range: { start: 3, end: 9 },
      score: 0.9,
      source_label: "远端路径",
      suffix: "etplan/",
    },
  ]);
  const view = render(
    <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
  );
  const terminal = terminalMock.instances.at(-1)!;

  await act(async () => {
    terminal.dataListener?.("cd /etc/n");
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("ginx/");

  const altNext = new KeyboardEvent("keydown", { key: "]", altKey: true, cancelable: true });
  act(() => {
    expect(terminal.customKeyEventHandler?.(altNext)).toBe(false);
  });
  expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("etplan/");

  const altPrev = new KeyboardEvent("keydown", { key: "[", altKey: true, cancelable: true });
  act(() => {
    expect(terminal.customKeyEventHandler?.(altPrev)).toBe(false);
  });
  expect(view.container.querySelector(".zt-command-ghost")?.textContent).toBe("ginx/");

  view.unmount();
});

it("disables completion and never swallows Escape or Tab in alternate-screen TUIs", async () => {
  const onInput = vi.fn();
  const onCompletionRequest = vi.fn().mockResolvedValue([
    {
      provider: "system",
      replacement_text: "echo",
      replacement_range: { start: 0, end: 2 },
      score: 0.9,
      source_label: "系统命令",
      suffix: "ho",
    },
  ]);
  const view = render(
    <XtermPane data="" onCompletionRequest={onCompletionRequest} onInput={onInput} />,
  );
  const terminal = terminalMock.instances.at(-1)!;
  (terminal.buffer.active as { type: string }).type = "alternate";

  await act(async () => {
    terminal.dataListener?.("ec");
    await Promise.resolve();
  });
  expect(onCompletionRequest).not.toHaveBeenCalled();
  expect(view.container.querySelector(".zt-command-ghost")).toBeNull();

  await act(async () => {
    terminal.dataListener?.("\x1b");
    terminal.dataListener?.("\t");
    await Promise.resolve();
  });
  expect(onInput).toHaveBeenCalledWith("\x1b");
  expect(onInput).toHaveBeenCalledWith("\t");
  view.unmount();
});

it("keeps in-flight cd resolution alive while typing the next command and blocks backspace rewrites in sync mode", async () => {
  let finishResolution: ((cwd: string | null) => void) | null = null;
  const onCwdResolve = vi.fn(
    () =>
      new Promise<string | null>((resolve) => {
        finishResolution = resolve;
      }),
  );
  const onInput = vi.fn();
  const onCompletionRequest = vi.fn().mockResolvedValue([
    {
      provider: "path",
      replacement_text: "ls 'My Files'",
      replacement_range: { start: 3, end: 5 },
      score: 0.9,
      source_label: "远端路径",
      suffix: " Files",
    },
  ]);
  const view = render(
    <XtermPane
      data=""
      initialCwd="/srv"
      syncInputActive
      onCwdResolve={onCwdResolve}
      onCompletionRequest={onCompletionRequest}
      onInput={onInput}
    />,
  );
  const terminal = terminalMock.instances.at(-1)!;

  await act(async () => {
    terminal.dataListener?.("cd logs\r");
    terminal.dataListener?.("ls My");
    finishResolution?.("/srv/logs");
    await Promise.resolve();
    await Promise.resolve();
  });
  // Typing next command must not discard the resolved cwd from cd logs.
  await act(async () => {
    terminal.dataListener?.(" ");
    await Promise.resolve();
    await Promise.resolve();
  });
  expect(onCompletionRequest).toHaveBeenLastCalledWith("ls My ", 6, "/srv/logs");

  // In sync mode, non-prefix backspace rewrite (\x7f) is blocked and Tab passes through safely.
  onInput.mockClear();
  await act(async () => {
    terminal.dataListener?.("\b");
    await Promise.resolve();
    await Promise.resolve();
  });
  await act(async () => {
    terminal.dataListener?.("\t");
    await Promise.resolve();
  });
  expect(onInput).not.toHaveBeenCalledWith(expect.stringContaining("\x7f"));
  expect(onInput).toHaveBeenLastCalledWith("\t");
  view.unmount();
});
