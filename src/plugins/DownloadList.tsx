import Hls from "hls.js";
import workerPath from "hls.js/dist/hls.worker.js?url";
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { pluginCommand, pluginError } from "./client";
import { platform } from "../environment";
import { IClose, IPlayF, ITrash } from "../icons";
import "./downloads.css";

export interface DownloadItem {
  id: string;
  title: string;
  pluginId: string;
  mediaId: string;
  playlistId?: string;
  episodeId?: string;
  episodeLabel?: string;
  quality?: string;
  format: string;
  kind: "hls" | "file" | "";
  status: "downloading" | "done" | "failed" | "canceled";
  bytesDone: number;
  bytesTotal?: number;
  segmentsDone: number;
  segmentsTotal: number;
  createdAt: number;
  updatedAt: number;
  error?: string;
  file?: string;
  durationSec?: number;
  url?: string;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let index = 0;
  let value = bytes;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index++;
  }
  return `${value >= 100 || index === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[index]}`;
}

function progressText(item: DownloadItem): string {
  if (item.status === "downloading") {
    if (item.format === "hls" && item.segmentsTotal > 0) {
      return `${item.segmentsDone} / ${item.segmentsTotal} 段 · ${formatBytes(item.bytesDone)}`;
    }
    if (item.bytesTotal) return `${formatBytes(item.bytesDone)} / ${formatBytes(item.bytesTotal)}`;
    return `已下载 ${formatBytes(item.bytesDone)}`;
  }
  if (item.status === "done") return `已完成 · ${formatBytes(item.bytesDone)}`;
  return item.error || (item.status === "canceled" ? "已取消" : "下载失败");
}

function progressValue(item: DownloadItem): number | undefined {
  if (item.format === "hls" && item.segmentsTotal > 0) {
    return Math.min(1, item.segmentsDone / item.segmentsTotal);
  }
  if (item.bytesTotal && item.bytesTotal > 0) {
    return Math.min(1, item.bytesDone / item.bytesTotal);
  }
  return undefined;
}

function OfflinePlayer({ item, onClose }: { item: DownloadItem; onClose: () => void }) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    const video = videoRef.current;
    if (!video || !item.url) return;
    if (item.kind === "hls" && Hls.isSupported()) {
      const hls = new Hls({ enableWorker: true, workerPath });
      hls.on(Hls.Events.ERROR, (_, data) => {
        if (data.fatal) setError("离线播放失败：" + data.type);
      });
      hls.loadSource(item.url);
      hls.attachMedia(video);
      return () => hls.destroy();
    }
    video.src = item.url;
    return () => {
      video.removeAttribute("src");
      video.load();
    };
  }, [item.id, item.url, item.kind]);
  return (
    <div className="hpp-offline-player" role="dialog" aria-modal="true" aria-label={item.title}>
      <div className="hpp-offline-bar">
        <div>
          <strong>{item.title}</strong>
          {item.episodeLabel && <span>{item.episodeLabel}</span>}
        </div>
        <button aria-label="关闭离线播放" onClick={onClose}>
          <IClose size={22} />
        </button>
      </div>
      <video ref={videoRef} controls autoPlay playsInline crossOrigin="anonymous" className="hpp-offline-video" />
      {error && <p role="alert" className="hpp-offline-error">{error}</p>}
    </div>
  );
}

export default function DownloadList() {
  const [items, setItems] = useState<DownloadItem[]>([]);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState("");
  const [playing, setPlaying] = useState<DownloadItem | null>(null);
  const load = useCallback(async () => {
    if (document.hidden) return;
    try {
      const result = await pluginCommand<DownloadItem[]>("download.list");
      setItems(result);
      setError("");
    } catch (e) {
      setError(pluginError(e));
    }
  }, []);
  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 1200);
    return () => window.clearInterval(timer);
  }, [load]);
  const cancel = async (id: string) => {
    setBusy(id);
    try {
      await pluginCommand("download.cancel", { id });
      await load();
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy("");
    }
  };
  const remove = async (item: DownloadItem) => {
    if (!window.confirm(`删除下载「${item.title}${item.episodeLabel ? " · " + item.episodeLabel : ""}」？`)) return;
    setBusy(item.id);
    try {
      await pluginCommand("download.remove", { id: item.id });
      setPlaying(old => (old?.id === item.id ? null : old));
      await load();
    } catch (e) {
      setError(pluginError(e));
    } finally {
      setBusy("");
    }
  };
  const saveToGallery = async (item: DownloadItem) => {
    setBusy(item.id);
    setError("");
    setNotice("");
    try {
      const result = await invoke<{ uri: string; name: string; mime: string; remuxed: boolean }>("save_download_to_gallery", { id: item.id });
      setNotice(`已保存到相册：${result.name}`);
    } catch (e) {
      setError(typeof e === "string" ? e : pluginError(e));
    } finally {
      setBusy("");
    }
  };
  return (
    <div className="hpp-downloads">
      {error && <p role="alert" className="hpp-download-error">{error}</p>}
      {notice && <p role="status" className="hpp-download-notice">{notice}</p>}
      {playing && <OfflinePlayer item={playing} onClose={() => setPlaying(null)} />}
      {!items.length && (
        <div className="hpp-empty">
          <h2>还没有离线下载</h2>
          <p>在播放器的“播放设置”里点“下载本集”，完成后可在这里离线播放。</p>
        </div>
      )}
      <div className="hpp-download-list">
        {items.map(item => (
          <article key={item.id} className={`hpp-download-item status-${item.status}`}>
            <div className="hpp-download-head">
              <div>
                <h3>{item.title}</h3>
                <p>{[item.episodeLabel, item.quality, item.format === "hls" ? "HLS" : item.format === "progressive" ? "视频文件" : ""].filter(Boolean).join(" · ") || "媒体"}</p>
              </div>
              <span className="hpp-download-status">
                {item.status === "downloading" ? "下载中" : item.status === "done" ? "已完成" : item.status === "canceled" ? "已取消" : "失败"}
              </span>
            </div>
            {item.status === "downloading" && <progress max={1} value={progressValue(item)} />}
            <p className="hpp-download-progress">{progressText(item)}</p>
            <div className="hpp-download-actions">
              {item.status === "done" && item.url && (
                <button disabled={busy === item.id} onClick={() => setPlaying(item)}>
                  <IPlayF size={14} />离线播放
                </button>
              )}
              {item.status === "done" && platform === "android" && (
                <button disabled={busy === item.id} onClick={() => void saveToGallery(item)}>
                  {busy === item.id ? "正在保存…" : "保存到相册"}
                </button>
              )}
              {item.status === "downloading" && (
                <button disabled={busy === item.id} onClick={() => void cancel(item.id)}>取消下载</button>
              )}
              {item.status !== "downloading" && (
                <button disabled={busy === item.id} onClick={() => void remove(item)}>
                  <ITrash size={14} />删除
                </button>
              )}
            </div>
          </article>
        ))}
      </div>
    </div>
  );
}
