import { useEffect, useId, useRef, useState } from "react";
import { fmtTime } from "../format";
import { registerBackHandler } from "../back";
import { useSeekInput } from "../useSeekInput";
import { IPip, IHeart, IHeartF, IList, IMore, ICheck, ICompress, IExpand, ILockF, INext, IPauseF, IPlayF, IVol, IVolMute } from "../icons";

type Props = {
  favorite?: boolean; onFavorite?: () => void;
  mobile?: boolean; onEpisodes?: () => void; onMore?: () => void;
  paused: boolean;
  time: number;
  duration: number;
  buffered?: number;
  rate: number;
  muted: boolean;
  volume: number;
  theater?: boolean;
  fullscreen?: boolean;
  visible?: boolean;
  seekEnabled?: boolean;
  seekKey?: string;
  nextDisabled?: boolean;
  nextTitle?: string;
  onToggle: () => void;
  onSeek: (t: number, source?: string) => void;
  onSeekInteraction?: (phase: string, input: string, target: number, pointerTarget?: number) => void;
  onRate: (r: number) => void;
  onMute: () => void;
  onVolume: (v: number) => void;
  onPip: () => void;
  onLock: () => void;
  onTheater?: () => void;
  onFullscreen: () => void;
  onNext?: () => void; onPrevious?: () => void;
};

const clock = (s: number) => fmtTime(Math.max(0, s || 0)).padStart(5, "0");
const SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2];

export default function PlayerControls({
  favorite=false, onFavorite, mobile=false, onEpisodes, onMore, paused, time, duration, buffered = 0, rate, muted, volume, theater = false, fullscreen = false,
  visible = true, seekEnabled = true, seekKey, nextDisabled = false, nextTitle = "下一个", onToggle, onSeek, onSeekInteraction, onRate, onMute, onVolume, onPip, onLock, onTheater, onFullscreen, onNext, onPrevious,
}: Props) {
  const [speedOpen, setSpeedOpen] = useState(false);
  const [speedIndex, setSpeedIndex] = useState(() => Math.max(0, SPEEDS.indexOf(rate)));
  const boxRef = useRef<HTMLDivElement>(null);
  const speedButtonRef = useRef<HTMLButtonElement>(null);
  const speedMenuRef = useRef<HTMLDivElement>(null);
  const speedMenuId = useId();
  const speedRestoreFocus = useRef(false);
  const seek = useSeekInput({ time, duration, enabled: seekEnabled, resetKey: seekKey, onInteraction: onSeekInteraction,
    onSeek: (target, input) => onSeek(target, `desktop_${input}`) });
  const pct = duration ? Math.min(100, (seek.time / duration) * 100) : 0;

  const closeSpeedMenu = (restoreFocus = false) => {
    speedRestoreFocus.current = restoreFocus;
    setSpeedOpen(false);
  };
  const openSpeedMenu = () => {
    setSpeedIndex(Math.max(0, SPEEDS.indexOf(rate)));
    setSpeedOpen(true);
  };

  useEffect(() => {
    if (!speedOpen) return;
    const outside = (e: PointerEvent) => { if (!boxRef.current?.contains(e.target as Node)) closeSpeedMenu(false); };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [speedOpen]);

  /* Esc 优先关闭菜单：复用播放器面板的返回拦截机制，避免退出播放或全屏。 */
  useEffect(() => {
    if (!speedOpen) return;
    return registerBackHandler(() => { closeSpeedMenu(true); return true; }, 10);
  }, [speedOpen]);

  /* 打开后聚焦当前选项；关闭后按需把焦点归还给"倍速"按钮。 */
  useEffect(() => {
    if (!speedOpen) {
      if (speedRestoreFocus.current) { speedRestoreFocus.current = false; speedButtonRef.current?.focus(); }
      return;
    }
    const items = Array.from(speedMenuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? []);
    items[Math.min(speedIndex, items.length - 1)]?.focus();
  }, [speedOpen, speedIndex]);

  /* 取当前播放器控制条内、菜单前后一个真正可聚焦的元素：排除禁用/负 tabindex/hidden/inert/不可见元素。 */
  const speedMenuTabTarget = (direction: 1 | -1) => {
    const menu = speedMenuRef.current, trigger = speedButtonRef.current, container = boxRef.current;
    const focusables = Array.from((container ?? document).querySelectorAll<HTMLElement>(
      'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]'
    )).filter(el => {
      if (menu?.contains(el) || el.tabIndex < 0 || el.closest("[inert]")) return false;
      const style = getComputedStyle(el);
      return style.visibility !== "hidden" && style.display !== "none" && el.getClientRects().length > 0;
    });
    const at = trigger ? focusables.indexOf(trigger) : -1;
    return (at >= 0 ? focusables[at + direction] : undefined) ?? trigger ?? null;
  };

  const onSpeedMenuKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault(); e.stopPropagation();
      setSpeedIndex(i => (i + (e.key === "ArrowDown" ? 1 : -1) + SPEEDS.length) % SPEEDS.length);
    } else if (e.key === "Home" || e.key === "End") {
      e.preventDefault(); e.stopPropagation();
      setSpeedIndex(e.key === "Home" ? 0 : SPEEDS.length - 1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault(); e.stopPropagation();
      onRate(SPEEDS[speedIndex]);
      closeSpeedMenu(true);
    } else if (e.key === "Tab") {
      /* WAI-ARIA menu button 模式：Tab/Shift+Tab 关闭菜单并继续文档焦点顺序，不做焦点死循环。 */
      e.preventDefault();
      const next = speedMenuTabTarget(e.shiftKey ? -1 : 1);
      closeSpeedMenu(false);
      next?.focus();
    }
  };

  return (
    <div ref={boxRef} className={`desktop-controls ${mobile?"hg-mobile-controls":""} ${fullscreen ? "is-fullscreen" : ""} ${visible ? "" : "is-hidden"}`}
      onPointerDown={(e) => e.stopPropagation()}>
      {!mobile&&<div className="hg-player-times"><span>{clock(seek.time)}</span><span>{clock(duration)}</span></div>}
      {mobile&&<div className="hg-player-times is-mobile"><span>{clock(seek.time)}</span><span>{clock(duration)}</span></div>}
      <div className={`desktop-seek ${seekEnabled ? "is-seekable" : ""}`}>
        <div className="desktop-seek-track">
          <span className="desktop-seek-buffer" style={{ width: `${Math.min(1, buffered) * 100}%` }} />
          <span className="desktop-seek-played" style={{ width: `${pct}%` }} />
        </div>
        <input aria-label="播放进度" type="range" {...seek.inputProps} />
      </div>

      {mobile ? <div className="hg-mobile-control-row"><button aria-label="锁定播放控制" onClick={onLock}><ILockF size={22}/></button><button aria-label="全屏" onClick={onFullscreen}><IExpand size={24}/></button></div> : <div className="desktop-control-row">
        {(onEpisodes || onPrevious) && <button className="player-control" aria-label="上一集" data-tooltip="上一集 PageUp" disabled={!onPrevious} onClick={onPrevious}><INext size={18} className="rotate-180"/></button>}
        <button className="player-control primary-play" aria-label={paused ? "播放" : "暂停"} data-tooltip={paused ? "播放 Space" : "暂停 Space"} onClick={onToggle}>
          {paused ? <IPlayF size={19} /> : <IPauseF size={18} />}
        </button>
        {onNext && (
          <button className="player-control" aria-label={nextTitle} data-tooltip={nextTitle} disabled={nextDisabled} onClick={onNext}>
            <INext size={18} strokeWidth={1.7} />
          </button>
        )}

        <div className="player-control-spacer" />
        <div className="player-speed-slot">
          <button ref={speedButtonRef} type="button" className={`player-control player-speed ${rate !== 1 ? "is-on" : ""}`} aria-label="倍速"
            aria-haspopup="menu" aria-expanded={speedOpen} aria-controls={speedMenuId}
            data-tooltip="播放速度" onClick={() => { if (speedOpen) closeSpeedMenu(true); else openSpeedMenu(); }}>
            {Number.isInteger(rate) ? rate.toFixed(1) : rate}x
          </button>
          {speedOpen && (
            <div ref={speedMenuRef} id={speedMenuId} className="player-speed-menu" role="menu" aria-label="播放速度" onKeyDown={onSpeedMenuKeyDown}>
              <span className="player-menu-title">播放速度</span>
              {SPEEDS.map((v, index) => (
                <button key={v} type="button" role="menuitemradio" aria-checked={rate === v} tabIndex={index === speedIndex ? 0 : -1}
                  onClick={() => { onRate(v); closeSpeedMenu(true); }}>
                  <span>{v === 1 ? "正常" : `${v}x`}</span>{rate === v && <ICheck size={14} />}
                </button>
              ))}
            </div>
          )}
        </div>
        <div className="player-volume">
          <button className="player-control" aria-label={muted ? "开启声音" : "静音"} data-tooltip="静音 M" onClick={onMute}>
            {muted || volume === 0 ? <IVolMute size={20} strokeWidth={1.6} /> : <IVol size={20} strokeWidth={1.6} />}
          </button>
          <div className="player-volume-slider">
            <input aria-label="音量" type="range" min={0} max={1} step={0.01} value={muted ? 0 : volume}
              style={{ "--fill": `${(muted ? 0 : volume) * 100}%` } as React.CSSProperties}
              onChange={(e) => onVolume(Number(e.target.value))} />
          </div>
        </div>
        <button className="player-control" aria-label="画中画" data-tooltip="画中画" onClick={onPip}><IPip size={20}/></button>
        <button className="player-control" aria-label="锁定播放控制" data-tooltip="锁定播放控制" onClick={onLock}><ILockF size={18}/></button>
        {onFavorite&&<button className={`player-control ${favorite?"is-on":""}`} aria-label={favorite?"取消本地收藏":"本地收藏"} aria-pressed={favorite} data-tooltip={favorite?"取消收藏":"收藏"} onClick={onFavorite}>{favorite?<IHeartF size={20}/>:<IHeart size={20}/>}</button>}
        {onEpisodes&&<button className="player-control" aria-label="选集" data-tooltip="选集 E" onClick={onEpisodes}><IList size={21}/></button>}
        <button className="player-control" aria-label={fullscreen ? "退出全屏" : "全屏"} data-tooltip={fullscreen ? "退出全屏 Esc" : "全屏 F"} onClick={onFullscreen}>
          {fullscreen ? <ICompress size={19} strokeWidth={1.6} /> : <IExpand size={19} strokeWidth={1.6} />}
        </button>
        <button className="player-control" aria-label="更多" data-tooltip="更多" onClick={onMore}><IMore size={22}/></button>
      </div>}
    </div>
  );
}
