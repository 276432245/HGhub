import { createContext, useCallback, useContext, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { platform } from "./environment";
import { setMobileImmersive, setSystemBarColor } from "./systemBars";
import type { SourceStart } from "./plugins/sourceMatching";
export type Tab = "home" | "category" | "search" | "profile";
export type Theme = "dark" | "light";
export type ThemePref = Theme | "system";
export type PageInput = { kind: "plugins"; focusId?: string } | { kind: "settings" } | { kind: "media"; pluginId: string; mediaId: string; start?: SourceStart } | { kind: "section"; pluginId: string; sectionId: string; title?: string } | { kind: "live"; pluginId: string } | { kind: "articles"; pluginId: string } | { kind: "article"; pluginId: string; articleId: string } | { kind: "feed"; pluginId: string } | { kind: "recommendations"; pluginId: string };
export type Page = PageInput & { key: string };
function read<T>(key: string, fallback: T): T { try { return JSON.parse(localStorage.getItem(key) || "null") ?? fallback; } catch { return fallback; } }
function useApplication() {
  const [themePref, setThemePref] = useState<ThemePref>(() => { const v = read<string>("hpp.theme", "system"); return v === "light" || v === "dark" || v === "system" ? v : "system"; });
  const [systemDark, setSystemDark] = useState(() => window.matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);
  const theme: Theme = themePref === "system" ? (systemDark ? "dark" : "light") : themePref;
  const [startPage, setStartPage] = useState<Tab>(() => { const value = read<string>("hpp.startPage", "home"); return ["home", "search", "category", "profile"].includes(value) ? value as Tab : "home"; });
  const [cardColumns, setCardColumns] = useState<number>(() => { const value = read<number>("hpp.cardColumns", 0); return [4, 5, 6, 7, 8].includes(value) ? value : 0; });
  const [tabIcons, setTabIcons] = useState(() => read<boolean>("hpp.tabIcons", false) === true);
  const [tab, setTabRaw] = useState<Tab>(startPage), [stack, setStack] = useState<Page[]>([]);
  const [muteOnStartup, setMuteOnStartup] = useState(() => read<boolean>("hpp.startMuted", true) !== false);
  const [volume, setVolume] = useState(() => { const v = read("hpp.volume", 0.7); return typeof v === "number" && Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : 0.7; });
  const [watching, setWatching] = useState(false);
  const [muted, setMuted] = useState(muteOnStartup);
  const [theater, setTheater] = useState(false), [fs, setFs] = useState(false), [clean, setClean] = useState(false);
  // 播放页切集时播放器会暂时停用，系统栏跟随页面和全屏状态。
  const immersive = watching || fs;
  useEffect(() => {
    if (platform !== "android" || !immersive) return;
    void setMobileImmersive(true).catch(() => {});
    return () => { void setMobileImmersive(false).catch(() => {}); };
  }, [immersive]);
  const [strictSecurity, setStrict] = useState(true), [strictSecurityReady, setSecurityReady] = useState(false), [securityPending, setPending] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    document.documentElement.classList.toggle("theme-light", theme === "light"); document.documentElement.style.colorScheme = theme;
    // 安卓宿主的状态栏留白由原生绘制，深/浅色要显式同步过去。
    void setSystemBarColor(getComputedStyle(document.documentElement).getPropertyValue("--p-canvas").trim()).catch(() => {});
  }, [theme]);
  useEffect(() => {
    try { localStorage.setItem("hpp.theme", JSON.stringify(themePref)); localStorage.setItem("hpp.startMuted", JSON.stringify(muteOnStartup)); localStorage.setItem("hpp.volume", JSON.stringify(volume)); } catch { setError("无法保存应用偏好"); }
  }, [themePref, muteOnStartup, volume]);
  useEffect(() => {
    try { localStorage.setItem("hpp.startPage", JSON.stringify(startPage)); localStorage.setItem("hpp.cardColumns", JSON.stringify(cardColumns)); localStorage.setItem("hpp.tabIcons", JSON.stringify(tabIcons)); }
    catch { setError("无法保存应用偏好"); }
  }, [startPage, cardColumns, tabIcons]);
  useEffect(() => { void invoke<{strict_security:boolean}>("app_boot").then(v => { setStrict(v.strict_security); setSecurityReady(true); }).catch(() => setError("无法读取网络设置")); }, []);
  const setStrictSecurity = useCallback(async (strict: boolean) => { setPending(true); try { setStrict(await invoke<boolean>("security_set", { strict })); } finally { setPending(false); } }, []);
  const setTab = useCallback((tab: Tab) => { setTabRaw(tab); setStack([]); }, []);
  const push = useCallback((p: PageInput) => setStack(old => [...old, { ...p, key: crypto.randomUUID() }]), []);
  const replace = useCallback((p: PageInput) => setStack(old => [...old.slice(0, -1), { ...p, key: crypto.randomUUID() }]), []);
  const pop = useCallback(() => setStack(old => old.slice(0, -1)), []);
  return { watching, setWatching, platform, theme, themePref, setTheme: setThemePref, startPage, setStartPage, cardColumns, setCardColumns, tabIcons, setTabIcons, tab, setTab, stack, push, replace, pop, muteOnStartup, setMuteOnStartup, volume, setVolume, muted, setMuted, theater, setTheater, fs, setFs, clean, setClean, strictSecurity, strictSecurityReady, securityPending, setStrictSecurity, error };
}
const Context = createContext<ReturnType<typeof useApplication>>(null!);
export const useStore = () => useContext(Context);
export function AppProvider({children}: {children: React.ReactNode}) { const value = useApplication(); return <Context.Provider value={value}>{children}</Context.Provider>; }
