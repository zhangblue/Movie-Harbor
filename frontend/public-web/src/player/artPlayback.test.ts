import { expect, it, vi } from "vitest";
import { hlsPaths, audioTrackLabel, mountArtPlayback } from "./artPlayback";

// 仅从正式站的受控 MP4 地址派生封装入口和播放清单。
it("derives same-origin paths only for controlled MP4 keys", () => {
  const key = "ab/ab000000000000000000000000000001.mp4";
  expect(hlsPaths(`/media/video/${key}`)).toEqual({
    status: `/api/media/hls/${key}`,
    master: `/media/video/${key}.hls-v1/master.m3u8`,
  });
  expect(hlsPaths(`https://other.invalid/media/video/${key}`)).toBeNull();
  expect(hlsPaths("/media/video/ab/cd000000000000000000000000000001.mp4")).toBeNull();
});

// 同语言及未知音轨保留序号，可逐条选择。
it("identifies each available audio track independently", () => {
  expect(audioTrackLabel("zho", 0)).toBe("中文 · 音轨 1");
  expect(audioTrackLabel("zh-Hans", 1)).toBe("中文 · 音轨 2");
  expect(audioTrackLabel("eng", 2)).toBe("英语 · 音轨 3");
  expect(audioTrackLabel("und", 3)).toBe("音轨 4");
});


// Safari 的原生 HLS 与当前媒体元素共用进度，切轨不更换视频源。
it("switches native HLS audio in the Artplayer control bar and can fall back", async () => {
  const src = "/media/video/ab/ab000000000000000000000000000001.mp4";
  const mount = document.createElement("div");
  const home = document.createElement("div");
  const video = document.createElement("video");
  home.append(video);
  document.body.append(mount, home);
  const english = { language: "en", enabled: true };
  const chinese = { language: "zh", enabled: false };
  const tracks = Object.assign(new EventTarget(), { 0: english, 1: chinese, length: 2 });
  Object.defineProperty(video, "audioTracks", { value: tracks });
  const canPlayType = vi.spyOn(video, "canPlayType").mockReturnValue("maybe");
  const play = vi.spyOn(video, "play").mockResolvedValue();
  const beforeSwap = vi.fn();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(null, { status: 200 })));
  const player = mountArtPlayback(mount, video, src, false, beforeSwap);
  try {
    await vi.waitFor(() => expect(video.getAttribute("src")).toBe(hlsPaths(src)?.master));
    video.currentTime = 3;
    tracks.dispatchEvent(new Event("addtrack"));
    const menu = mount.querySelector(".mh-audio-menu")!;
    mount.querySelector<HTMLButtonElement>(".mh-audio-control > button")!.click();
    expect(menu.hasAttribute("hidden")).toBe(false);
    const option = Array.from(menu.querySelectorAll("button")).find(button => button.textContent?.startsWith("中文"))!;
    option.click();
    expect(english.enabled).toBe(false);
    expect(chinese.enabled).toBe(true);
    expect(video.currentTime).toBe(3);
    expect(play).not.toHaveBeenCalled();
    expect(player.fallback()).toBe(true);
    expect(player.fallback()).toBe(false);
    expect(beforeSwap).toHaveBeenCalledTimes(2);
    expect(video.getAttribute("src")).toBe(src);
  } finally {
    player.destroy();
    expect(video.parentElement).toBe(home);
    mount.remove();
    home.remove();
    canPlayType.mockRestore();
    play.mockRestore();
    vi.unstubAllGlobals();
  }
});

// 单音轨的名称通过媒体接口读取，浏览器不提供原生 AudioTrackList 时也能显示。
it.each([
  [{ title: "原声配音", language: "eng" }, "音轨 · 原声配音"],
  [{ title: null, language: "zho" }, "音轨 · 中文"],
  [{ title: null, language: "und" }, "音轨 1"],
])("shows the only audio track without offering a switch", async (single_audio, label) => {
  const src = "/media/video/ab/ab000000000000000000000000000001.mp4";
  const mount = document.createElement("div");
  const home = document.createElement("div");
  const video = document.createElement("video");
  home.append(video);
  document.body.append(mount, home);
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(Response.json({ single_audio })));
  const beforeSwap = vi.fn();
  const player = mountArtPlayback(mount, video, src, false, beforeSwap);
  try {
    await vi.waitFor(() => expect(mount.querySelector(".mh-single-audio")?.textContent).toBe(label));
    expect(mount.querySelector(".mh-audio-control > button")?.hasAttribute("hidden")).toBe(true);
    expect(beforeSwap).not.toHaveBeenCalled();
    expect(video.getAttribute("src")).toBe(src);
  } finally {
    player.destroy();
    mount.remove();
    home.remove();
    vi.unstubAllGlobals();
  }
});
