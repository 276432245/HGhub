import { invoke, isTauri } from "@tauri-apps/api/core";
import { platform } from "./environment";

/** 安卓宿主：显示/隐藏状态栏与导航栏（沉浸播放）。其它平台由页面自身摆放。 */
export async function setMobileImmersive(immersive: boolean): Promise<void> {
  if (platform === "android" && isTauri()) await invoke("set_immersive", { immersive });
}

/** 安卓宿主：状态栏/导航栏的留白按页面画布色绘制，系统图标深浅随之反色。 */
export async function setSystemBarColor(color: string): Promise<void> {
  if (platform === "android" && isTauri()) await invoke("set_system_bar_color", { color });
}
