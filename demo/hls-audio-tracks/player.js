"use strict";

const video = document.querySelector("#video");
const start = document.querySelector("#start");
const play = document.querySelector("#play");
const position = document.querySelector("#position");
const time = document.querySelector("#time");
const mute = document.querySelector("#mute");
const options = document.querySelector("#options");
const statusLine = document.querySelector("#status");
const mode = document.querySelector("#mode");
const trackButtons = new Map();
let player;
let currentTracks = [];

// 根据 HLS 标签识别测试音效，保留浏览器实际报告的未知轨道名称。
function describeTrack(track, index) {
  const descriptors = [track.label, track.originalLanguage, track.language]
    .filter(Boolean).map(value => value.toLowerCase());
  if (descriptors.some(value => value === "rain" || value === "x-rain")) return "雨声";
  if (descriptors.some(value => value === "train" || value === "x-train")) return "列车声";
  return track.label || ("音轨 " + (index + 1));
}

// 重用按钮以保留键盘焦点，并用 Shaka 报告的选中状态更新音轨列表。
function refreshTracks() {
  currentTracks = player.getAudioTracks();
  const active = currentTracks.findIndex(track => track.active);
  currentTracks.forEach((track, index) => {
    let parts = trackButtons.get(index);
    if (!parts) {
      const button = document.createElement("button");
      const title = document.createElement("span");
      const state = document.createElement("small");
      button.type = "button";
      button.className = "track";
      button.append(title, state);
      // 点击时使用最新快照，避免切轨事件更新后继续引用旧音轨。
      button.addEventListener("click", () => selectTrack(index));
      options.append(button);
      parts = { button, title, state };
      trackButtons.set(index, parts);
    }
    parts.title.textContent = describeTrack(track, index);
    parts.button.setAttribute("aria-pressed", String(track.active));
    parts.state.textContent = track.active ? "已选中" : "";
  });
  for (const [index, parts] of trackButtons) {
    if (index >= currentTracks.length) {
      parts.button.remove();
      trackButtons.delete(index);
    }
  }
  statusLine.textContent = active >= 0
    ? "已选音轨：" + describeTrack(currentTracks[active], active)
    : (currentTracks.length ? "请选择音轨。" : "当前浏览器暂未报告可选音轨。");
}

// 将轨道交给 Shaka 切换，实际选中状态由播放事件回读。
function selectTrack(index) {
  const track = currentTracks[index];
  if (!track || track.active) return;
  player.selectAudioTrack(track);
  refreshTracks();
}

// 根据时间进度更新自定义播放控件。
function formatTime(seconds) {
  const whole = Math.max(0, Math.floor(seconds || 0));
  return Math.floor(whole / 60) + ":" + String(whole % 60).padStart(2, "0");
}

// 同步播放按钮、时间轴和静音状态，覆盖暂停和播放结束。
function refreshPlayback() {
  const duration = Number.isFinite(video.duration) ? video.duration : 36;
  position.max = String(duration);
  position.value = String(video.currentTime);
  time.textContent = formatTime(video.currentTime) + " / " + formatTime(duration);
  start.hidden = !video.paused;
  play.textContent = video.paused ? "播放" : "暂停";
  mute.textContent = video.muted ? "取消静音" : "静音";
  mute.setAttribute("aria-pressed", String(video.muted));
}

// 由用户手势开始播放，兼容 iPhone 的有声视频播放策略。
async function togglePlayback() {
  try {
    if (video.paused) await video.play();
    else video.pause();
  } catch {
    statusLine.textContent = "播放未开始，请再次点击播放。";
  }
}

// 将加载错误显示在页面上，便于区分网络问题和音轨切换问题。
function showError(error) {
  statusLine.textContent = "无法加载或播放此测试视频" + (error?.code ? "（Shaka 错误 " + error.code + "）" : "") + "。";
}

// 加载同源 HLS 测试清单，监听 Shaka 和原生 HLS 的音轨变化。
async function initialize() {
  try {
    shaka.polyfill.installAll();
    if (!shaka.Player.isBrowserSupported()) {
      statusLine.textContent = "当前浏览器不满足 Shaka Player 的播放要求。";
      return;
    }
    player = new shaka.Player();
    await player.attach(video);
    player.addEventListener("error", event => showError(event.detail));
    for (const event of ["trackschanged", "audiotrackschanged", "variantchanged", "adaptation"]) {
      player.addEventListener(event, refreshTracks);
    }
    video.audioTracks?.addEventListener("change", refreshTracks);
    video.audioTracks?.addEventListener("addtrack", refreshTracks);
    await player.load("./media/master.m3u8");
    mode.textContent = player.getLoadMode() === shaka.Player.LoadMode.SRC_EQUALS
      ? "HLS · 浏览器原生解码" : "HLS · MediaSource";
    for (const control of [start, play, position, mute]) control.disabled = false;
    refreshTracks();
    refreshPlayback();
  } catch (error) {
    showError(error);
  }
}

start.addEventListener("click", togglePlayback);
play.addEventListener("click", togglePlayback);
mute.addEventListener("click", () => { video.muted = !video.muted; });
position.addEventListener("input", () => { video.currentTime = Number(position.value); });
for (const event of ["timeupdate", "play", "pause", "ended", "volumechange"]) {
  video.addEventListener(event, refreshPlayback);
}
initialize();
