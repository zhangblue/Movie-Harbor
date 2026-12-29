import { useLayoutEffect, useRef, useState } from "react";
import { completeProgress, clearProgress, getProgress, saveProgress, type PlaybackContentKey } from "./progressStore";
import { useViewer } from "../auth/ViewerContext";
import { usePlaybackRecovery } from "./usePlaybackRecovery";
import { mountArtPlayback, type ArtPlayback } from "./artPlayback";
import { isStyledSubtitle, StyledSubtitle } from "./StyledSubtitle";

// 由电影或剧集播放页渲染视频并选择原生字幕或 JASSUB 渲染，协调播放状态与本地进度。
export function VideoPlayer({ contentKey, src, subtitleUrl, title, viewerId, seriesId, resume, onComplete }: {
  contentKey: PlaybackContentKey;
  src: string;
  subtitleUrl?: string | null;
  title: string;
  viewerId?: string;
  seriesId?: string;
  resume?: boolean;
  onComplete?: () => void;
}) {
  const { syncProgress, authenticated, validate } = useViewer();
  const videoRef = useRef<HTMLVideoElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const artPlayback = useRef<ArtPlayback | null>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const styledSubtitleUrl = isStyledSubtitle(subtitleUrl) ? subtitleUrl : undefined;
  const lastSavedAt = useRef(Date.now());
  const savedProgress = useRef(getProgress(contentKey, undefined, viewerId));
  const canPersist = useRef(savedProgress.current === null);
  const completed = useRef(savedProgress.current?.completed ?? false);
  const lastPosition = useRef(savedProgress.current?.position ?? 0);
  const lastDuration = useRef(savedProgress.current?.duration ?? 0);
  const restorePosition = useRef<number | null>(null);
  const recovery = usePlaybackRecovery(src, videoRef, authenticated, validate);
  const [resumeChoice, setResumeChoice] = useState<"pending" | "continue" | "start">(
    savedProgress.current ? (viewerId && resume ? "continue" : "pending") : "start",
  );

  // 播放时间有效且未处于重载归零阶段时记录位置，供故障后精确恢复。
  const rememberPosition = (video = videoRef.current) => {
    if (video && canPersist.current && !recovery.blocksProgress.current && restorePosition.current === null
      && !(video.error && video.currentTime === 0 && lastPosition.current > 0)
      && Number.isFinite(video.currentTime) && video.currentTime >= 0 && Number.isFinite(video.duration) && video.duration > 0) {
      lastPosition.current = Math.min(video.currentTime, video.duration);
      lastDuration.current = video.duration;
    }
  };

  // 只在允许保存的阶段统一持久化有效位置，随后尽力同步；同步失败不影响播放恢复。
  const persistPosition = (position: number, duration: number) => {
    if (!canPersist.current || completed.current || recovery.blocksProgress.current || restorePosition.current !== null) return;
    const savedAt = saveProgress(contentKey, position, duration, undefined, viewerId, seriesId);
    if (savedAt !== null && viewerId) void syncProgress();
    lastSavedAt.current = Date.now();
  };

  // 在播放暂停、定期更新或离页时保存进度；用户尚未选择恢复方式时保留旧记录。
  const persist = (video = videoRef.current) => {
    if (!video) return;
    if (video.error && video.currentTime === 0 && lastPosition.current > 0) return;
    persistPosition(video.currentTime, video.duration);
  };

  // 出错或重载前保留最后有效位置；媒体错误已将时间清零时不能覆盖之前确认的位置。
  const captureRecoveryPosition = () => {
    const video = videoRef.current;
    if (video && (video.currentTime > 0 || lastPosition.current === 0)) { rememberPosition(video); persist(video); }
    else if (lastPosition.current > 0 && lastDuration.current > 0) persistPosition(lastPosition.current, lastDuration.current);
  };

  // 手动重试先保存位置，再交给恢复流程复核权限；真正 load 前才登记待恢复位置。
  const retryPlayback = () => {
    captureRecoveryPosition();
    recovery.retry(
      () => { restorePosition.current = lastPosition.current; },
      () => { if (!artPlayback.current?.fallback()) videoRef.current?.load(); },
    );
  };

  // 在元数据可用且选择继续播放时恢复保存位置，并限制在视频时长内。
  const restoreSavedPosition = (video: HTMLVideoElement) => {
    if (!savedProgress.current) return;
    video.currentTime = Math.max(0, Math.min(savedProgress.current.position, video.duration));
  };

  useLayoutEffect(() => {
    const video = videoRef.current;
    // 开发环境重复执行 Effect 时恢复已清理的视频源，使播放器可继续加载。
    if (video && video.getAttribute("src") !== src) video.setAttribute("src", src);
    const container = containerRef.current;
    if (!video || !container) return;
    // 同一媒体元素承接 Artplayer、字幕、进度及原片回退。换源过程中保护最后确认的位置。
    const player = mountArtPlayback(container, video, src, Boolean(styledSubtitleUrl), () => {
      if (restorePosition.current === null) {
        captureRecoveryPosition();
        restorePosition.current = lastPosition.current;
      }
    });
    artPlayback.current = player;
    // 页面隐藏或卸载前保存当前播放进度。
    const flush = () => persist();
    window.addEventListener("pagehide", flush);
    window.addEventListener("beforeunload", flush);
    return () => {
      window.removeEventListener("pagehide", flush);
      window.removeEventListener("beforeunload", flush);
      // 切换内容或卸载前保存位置并释放媒体源，避免旧视频继续播放。
      persist(video);
      player.destroy();
      artPlayback.current = null;
      video?.pause();
      video?.removeAttribute("src");
      video?.load();
    };
  }, [contentKey, src, subtitleUrl]);

  // 用户选择从头播放时清除旧进度并将播放位置归零。
  const chooseStart = () => {
    canPersist.current = true;
    completed.current = false;
    lastPosition.current = 0;
    // 重载尚在等待元数据时也同步更新待恢复位置，后到事件必须服从用户最新选择。
    if (restorePosition.current !== null) restorePosition.current = 0;
    clearProgress(contentKey, undefined, viewerId);
    if (viewerId) void syncProgress();
    savedProgress.current = null;
    setResumeChoice("start");
    if (videoRef.current) videoRef.current.currentTime = 0;
  };
  // 用户选择继续播放时允许写入进度，并在元数据就绪后恢复位置。
  const chooseContinue = () => {
    canPersist.current = true;
    setResumeChoice("continue");
    const video = videoRef.current;
    if (video && video.readyState >= HTMLMediaElement.HAVE_METADATA) restoreSavedPosition(video);
  };

  return <div className="video-player">
    <div className="video-stage" ref={stageRef}>
      <div inert={resumeChoice === "pending"}>
        <div className="mh-art-player" ref={containerRef} />
        <div>
          <video
            ref={videoRef}
            data-testid="native-video"
            aria-label={title}
            playsInline
            controlsList={styledSubtitleUrl ? "nofullscreen" : undefined}
            disablePictureInPicture={Boolean(styledSubtitleUrl)}
            tabIndex={resumeChoice === "pending" ? -1 : undefined}
            preload="metadata"
            src={src}
            onLoadedMetadata={(event) => {
              // 重载元数据就绪后先恢复故障前位置，等待播放按钮，不触发自动播放。
              if (restorePosition.current !== null) {
                const video = event.currentTarget;
                if (!Number.isFinite(video.duration) || video.duration <= 0) return;
                if (resumeChoice !== "pending") {
                  video.currentTime = Math.max(0, Math.min(restorePosition.current, video.duration));
                }
                restorePosition.current = null;
                recovery.restored();
                return;
              }
              // 元数据给出真实时长后只恢复位置，等用户通过控制栏开始播放。
              if (resumeChoice !== "continue" || !savedProgress.current) return;
              restoreSavedPosition(event.currentTarget);
            }}
            onTimeUpdate={() => {
              rememberPosition();
              // 播放过程中最多每五秒写一次本地进度，暂停和离页仍由各自事件立即保存。
              if (Date.now() - lastSavedAt.current >= 5_000) persist();
            }}
            onPause={() => { rememberPosition(); persist(); }}
            onPlay={() => {
              // 历史入口只定位，实际开始播放后才允许记录新的观看时间和进度。
              if (resumeChoice === "continue") canPersist.current = true;
              completed.current = false;
            }}
            onEnded={(event) => {
              // 重载尚未恢复的位置和错误事件不能制造虚假的“已看完”记录。
              if (recovery.blocksProgress.current || restorePosition.current !== null || !canPersist.current || event.currentTarget.error) return;
              // 只有浏览器确认 ended 时标记完成；随后让剧集页把游标推进到下一集。
              completed.current = true;
              completeProgress(contentKey, event.currentTarget.currentTime, event.currentTarget.duration, undefined, viewerId, seriesId);
              if (viewerId) void syncProgress();
              onComplete?.();
            }}
            onCanPlay={() => recovery.ready()}
            onPlaying={() => recovery.ready(true)}
            onWaiting={() => recovery.waiting()}
            onStalled={() => recovery.waiting()}
            onError={(event) => {
              // React 媒体错误可冒泡；只对视频元素自身的错误保存位置并启动恢复。
              if (event.target !== event.currentTarget) return;
              if (artPlayback.current?.fallback()) return;
              captureRecoveryPosition();
              recovery.fail(event.currentTarget.error?.code);
            }}
          >
            {/* 浏览器绘制 WebVTT，开关由 Artplayer 控制栏提供。 */}
            {subtitleUrl && !styledSubtitleUrl && <track key={subtitleUrl} kind="subtitles" label="字幕" srcLang="und" src={subtitleUrl} default />}
          </video>
        </div>
      </div>
      {styledSubtitleUrl && <StyledSubtitle key={styledSubtitleUrl} url={styledSubtitleUrl} videoRef={videoRef} stageRef={stageRef} />}
    </div>
    <div className="playback-feedback" aria-busy={recovery.busy}>
      <p className={`playback-message${recovery.error ? " playback-error" : ""}`} role={recovery.error ? "alert" : "status"}>{recovery.message}</p>
      {recovery.canRetry && <button type="button" className="pill" disabled={recovery.busy} onClick={retryPlayback}>重新加载视频</button>}
    </div>
    {resumeChoice === "pending" && <section className="resume-prompt" role="dialog" aria-label="选择播放位置">
      <p>检测到本浏览器保存的观看进度。</p>
      <div className="player-actions">
        <button type="button" className="pill is-active" autoFocus onClick={chooseContinue}>继续播放</button>
        <button type="button" className="pill" onClick={chooseStart}>从头播放</button>
      </div>
    </section>}
  </div>;
}
