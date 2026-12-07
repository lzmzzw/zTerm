// Author: Liz
import type { AppSettings } from "./settingsStore";

export const TERMINAL_APPEARANCE_CHANGED_EVENT = "zterm:appearance-changed";

export function applyAppSettings(settings: AppSettings) {
  const root = document.documentElement;
  const systemTheme = window.matchMedia?.("(prefers-color-scheme: light)").matches ? "light" : "dark";
  const theme = settings.theme === "system" ? systemTheme : settings.theme;
  root.dataset.ztTheme = theme;
  root.style.setProperty("--zt-font-size-ui", `${settings.ui_font_size}px`);
  root.style.setProperty("--zt-terminal-font-size", `${settings.terminal_font_size}px`);
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event(TERMINAL_APPEARANCE_CHANGED_EVENT));
  }
}

export function subscribeSystemThemeChange(settings: AppSettings) {
  if (settings.theme !== "system" || typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const media = window.matchMedia("(prefers-color-scheme: light)");
  const onChange = () => applyAppSettings(settings);
  if (typeof media.addEventListener === "function") {
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }
  if (typeof media.addListener === "function") {
    media.addListener(onChange);
    return () => media.removeListener(onChange);
  }
  return () => {};
}
