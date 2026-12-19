import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import Hls from "hls.js";
import workerPath from 'hls.js/dist/hls.worker.js?url';
import { hlsPlaybackPath } from '../plugins/mediaCapabilities';
import { playbackTiming } from '../plugins/playbackTiming';
import { pluginCommand, type PreparedMedia } from "../plugins/client";

export interface HlsLevelInfo {
  index: number; height: number; bitrate: number; name?: string;
}
export interface VideoHandle {
  el: () => HTMLVideoElement | null;
  play: () => void; pause: () => void; toggle: () => void;
  seek: (time: number, source?: string) => void;
  rate: (rate: number) => void; mute: (muted: boolean) => void; volume: (volume: number) => void;
  setLevel: (index: number) => void;
}
interface Props {
  media: PreparedMedia; position: number; active: boolean; autoPlay?: boolean;
  poster?: string; muted: boolean; volume: number; rate: number; fit: "contain" | "cover";
  scale: number; panX: number; panY: number; isGesturing: boolean;
  onClick: () => void; onTime: (t: number) => void; onDuration: (d: number) => void;
  onSize: (w: number,h: number) => void; onBuffered: (fraction: number) => void;
  onBuffer?: (seconds: number) => void;
  onPlaying: () => void; onPause: () => void; onWaiting: () => void;
  onEnded?: () => void; onError: () => void;
  onHlsLevels?: (levels: HlsLevelInfo[]) => void;
}

/** Same surface/handle as the original player, loading only host-prepared media URLs. */
export default forwardRef<VideoHandle, Props>(function VideoSurface(props, forwarded) {
  const ref=useRef<HTMLVideoElement>(null), latest=useRef(props), hls=useRef<Hls|null>(null);
  const hlsState=useRef<{ url: string; manifestParsed: boolean; manifestLoading: boolean; stopped: boolean }|null>(null);
  const playAttempt=useRef(0), wantsPlay=useRef(props.autoPlay!==false);
  latest.current=props;
  const stopHlsLoad=()=>{
    const engine=hls.current;
    if(!engine)return;
    engine.stopLoad();
    if(hlsState.current){
      hlsState.current.stopped=true;
      if(!hlsState.current.manifestParsed)hlsState.current.manifestLoading=false;
    }
  };
  const resumeHlsLoad=(targetPos?: number)=>{
    const engine=hls.current;
    const st=hlsState.current;
    if(!engine||!st)return;
    const v=ref.current;
    const pos=targetPos??(v&&v.readyState>=1?v.currentTime:Math.max(0,latest.current.position));
    if(!st.manifestParsed){
      if(!st.manifestLoading){
        st.manifestLoading=true;
        st.stopped=false;
        engine.loadSource(st.url);
        engine.startLoad(pos);
      }else if(st.stopped){
        st.stopped=false;
        engine.startLoad(pos);
      }
      return;
    }
    st.stopped=false;
    engine.startLoad(pos);
  };
  const play=()=>{
    const v=ref.current;
    if(!v || !latest.current.active || document.hidden)return;
    wantsPlay.current=true;
    if(hls.current && hlsState.current && (hlsState.current.stopped || (!hlsState.current.manifestParsed && !hlsState.current.manifestLoading) || !hls.current.loadingEnabled)){
      resumeHlsLoad();
    }
    const attempt=++playAttempt.current, sessionId=latest.current.media.sessionId;
    if(v.paused || v.readyState<3)latest.current.onWaiting();
    void v.play().catch((error:unknown)=>{
      if(attempt!==playAttempt.current || sessionId!==latest.current.media.sessionId || !latest.current.active || document.hidden)return;
      const name=(error as {name?:string})?.name;
      if(name==='AbortError')return; // Source changes and pause interrupt pending play promises.
      if(name==='NotAllowedError'){wantsPlay.current=false;latest.current.onPause();}
      else latest.current.onError();
    });
  };
  const pause=()=>{wantsPlay.current=false;playAttempt.current++;const v=ref.current;if(!v)return;const alreadyPaused=v.paused;v.pause();if(alreadyPaused)latest.current.onPause();};
  useImperativeHandle(forwarded,()=>({
    el:()=>ref.current, play, pause,
    toggle:()=>{const v=ref.current;if(v?.paused)play();else pause();},
    seek:(t)=>{const v=ref.current;if(!v || !Number.isFinite(t) || !Number.isFinite(v.duration))return;const target=Math.max(0,Math.min(v.duration-.15,t));resumeHlsLoad(target);v.currentTime=target;latest.current.onTime(target);},
    rate:r=>{if(ref.current)ref.current.playbackRate=r;},mute:m=>{if(ref.current)ref.current.muted=m;},volume:n=>{if(ref.current)ref.current.volume=n;},
    setLevel:(index)=>{const engine=hls.current;if(!engine)return;if(index<0)engine.currentLevel=-1;else if(index<engine.levels.length)engine.currentLevel=index;},
  }),[]);
  useEffect(()=>{
    const v=ref.current!;let disposed=false,failed=false,resume=false;
    playAttempt.current++;wantsPlay.current=latest.current.autoPlay!==false;
    const started=performance.now(); let firstFrame: number | undefined;
    const p=latest.current;
    let ended=false, previousTime=v.currentTime;
    const finish=()=>{if(!disposed&&!ended){ended=true;latest.current.onEnded?.();}};
    const timeUpdate=()=>{
      const time=v.currentTime, advanced=time>previousTime+.01;
      if(time<previousTime-.5)ended=false;
      previousTime=time;
      if(advanced&&wantsPlay.current&&latest.current.active&&!document.hidden&&!v.seeking&&Number.isFinite(v.duration)&&v.duration>0&&time>=v.duration-.3)finish();
    };
    const activity=(playing:boolean)=>void pluginCommand("media.activity",{sessionId:p.media.sessionId,version:p.media.version,playing}).then(()=>{if(!playing)window.dispatchEvent(new Event("hpp.playback.idle"));}).catch(()=>{});
    const fail=()=>{if(!disposed&&!failed){failed=true;latest.current.onError();}};
    const metadata=()=>{if(p.position>0&&Number.isFinite(v.duration)){v.currentTime=Math.min(p.position,Math.max(0,v.duration-.15));previousTime=v.currentTime;}if(latest.current.active&&wantsPlay.current)play();};
    const seeked=()=>{previousTime=v.currentTime;};
    const playing=()=>{if(!disposed){activity(true);latest.current.onPlaying();}};
    const paused=()=>{if(!disposed&&v.paused){activity(false);latest.current.onTime(v.currentTime);if(!v.ended){if(wantsPlay.current&&latest.current.active&&v.readyState<3)latest.current.onWaiting();else latest.current.onPause();}}};
    const visibility=()=>{
      if(document.hidden){
        resume=wantsPlay.current||!v.paused;
        v.pause();
        stopHlsLoad();
      }else if(latest.current.active){
        const shouldPlay=resume;
        resume=false;
        if(shouldPlay || (hlsState.current?.stopped && v.readyState<1)){
          resumeHlsLoad();
        }
        if(shouldPlay)play();
      }
    };
    v.muted=p.muted;v.volume=p.volume;v.playbackRate=p.rate;
    v.addEventListener("loadedmetadata",metadata);v.addEventListener("error",fail);v.addEventListener("playing",playing);v.addEventListener("pause",paused);v.addEventListener("ended",finish);v.addEventListener("timeupdate",timeUpdate);v.addEventListener("seeked",seeked);document.addEventListener("visibilitychange",visibility);
    if(p.media.format==="hls"&&hlsPlaybackPath(v)==="mse"){
      const shouldLoad=p.active&&!document.hidden;
      const engine=new Hls({enableWorker:true,workerPath,autoStartLoad:shouldLoad,startPosition:Math.max(0,p.position),backBufferLength:30,interstitialsController:undefined,contentSteeringController:undefined,enableInterstitialPlayback:false});
      hls.current=engine;
      hlsState.current={url:p.media.url,manifestParsed:false,manifestLoading:shouldLoad,stopped:!shouldLoad};
      engine.attachMedia(v);
      if(shouldLoad)engine.loadSource(p.media.url);
      engine.on(Hls.Events.MANIFEST_PARSED,(_,data)=>{if(hlsState.current){hlsState.current.manifestParsed=true;hlsState.current.manifestLoading=false;}const levels=(data.levels||[]).map((level,index)=>({index,height:Number(level.height)||0,bitrate:Number(level.bitrate)||0,name:typeof level.name==="string"?level.name:undefined}));latest.current.onHlsLevels?.(levels);});
      engine.on(Hls.Events.ERROR,(_,data)=>{if(data.fatal){if(hlsState.current){hlsState.current.stopped=true;hlsState.current.manifestLoading=false;}fail();}});
    }else v.src=p.media.url;
    playbackTiming(p.media.sessionId,'media-load');
    if(v.requestVideoFrameCallback)firstFrame=v.requestVideoFrameCallback(()=>{if(!disposed){playbackTiming(p.media.sessionId,'first-frame',started);if(p.media.requestedAt!==undefined)playbackTiming(p.media.sessionId,'intent-to-first-frame',p.media.requestedAt);}});
    const expiry=p.media.playback.expiresAt;
    const timer=expiry?window.setTimeout(fail,Math.max(1000,Math.min(2_147_483_647,expiry-Date.now()-5000))):undefined;
    return()=>{disposed=true;playAttempt.current++;if(firstFrame!==undefined)v.cancelVideoFrameCallback(firstFrame);clearTimeout(timer);activity(false);document.removeEventListener("visibilitychange",visibility);v.removeEventListener("loadedmetadata",metadata);v.removeEventListener("error",fail);v.removeEventListener("playing",playing);v.removeEventListener("pause",paused);v.removeEventListener("ended",finish);v.removeEventListener("timeupdate",timeUpdate);v.removeEventListener("seeked",seeked);hls.current?.destroy();hls.current=null;hlsState.current=null;v.pause();v.removeAttribute("src");v.load();};
  },[props.media.sessionId,props.media.version]);
  useEffect(()=>{const v=ref.current;if(v){v.muted=props.muted;v.volume=props.volume;v.playbackRate=props.rate;}},[props.muted,props.volume,props.rate]);
  useEffect(()=>{if(!props.active||document.hidden){ref.current?.pause();stopHlsLoad();}else if(hls.current&&hlsState.current&&(hlsState.current.stopped||(!hlsState.current.manifestParsed&&!hlsState.current.manifestLoading))){resumeHlsLoad();}},[props.active,props.media.sessionId,props.media.version]);
  const dimensions=()=>{const v=ref.current!;if(Number.isFinite(v.duration))latest.current.onDuration(v.duration);if(v.videoWidth)latest.current.onSize(v.videoWidth,v.videoHeight);};
  const buffered=(v:HTMLVideoElement)=>{props.onBuffered(v.duration&&v.buffered.length?v.buffered.end(v.buffered.length-1)/v.duration:0);let ahead=0;for(let i=0;i<v.buffered.length;i++)if(v.buffered.start(i)<=v.currentTime+.1&&v.buffered.end(i)>v.currentTime)ahead=v.buffered.end(i)-v.currentTime;props.onBuffer?.(ahead);};
  return <div className="absolute inset-0 overflow-hidden" onClick={props.onClick}>
    <video ref={ref} playsInline preload="auto" autoPlay={props.autoPlay && props.active} crossOrigin="anonymous" poster={props.poster} className="w-full h-full"
      style={{objectFit:props.fit,transform:`translate(${props.panX}px, ${props.panY}px) scale(${props.scale})`,transition:props.isGesturing?"none":"transform .18s ease"}}
      onLoadedMetadata={dimensions} onLoadedData={dimensions} onTimeUpdate={e=>{props.onTime(e.currentTarget.currentTime);buffered(e.currentTarget);}}
      onProgress={e=>buffered(e.currentTarget)}
      onPlay={()=>{if(!ref.current?.paused){wantsPlay.current=true;props.onWaiting();}}}
      onWaiting={()=>{if(!ref.current?.paused)props.onWaiting();}} onSeeking={()=>{if(!ref.current?.paused)props.onWaiting();}} onSeeked={()=>{const v=ref.current;if(v&&!v.paused&&v.readyState>=3)props.onPlaying();}}>
      {props.media.playback.subtitles?.filter(t=>t.format==="vtt").map((t,i)=><track key={t.url} kind="subtitles" src={t.url} label={t.label||t.language||`字幕 ${i+1}`} srcLang={t.language} default={t.default}/>)}
    </video>
  </div>;
});
