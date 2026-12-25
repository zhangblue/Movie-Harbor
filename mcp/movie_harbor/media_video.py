"""用 FFprobe 探测真实轨道，并按网站的 MP4 编码要求调用 FFmpeg。"""
import asyncio
import json
import math
import os
import re
import stat
from uuid import uuid4

from .common import ToolError
from .media_files import check_file, generated_root, identity, record_generated


async def run_process(command, *args, pass_fds=()):
    """直接传递参数，不启用 shell；取消请求或输出超限时回收子进程。"""
    try:
        # 让 Python 启动独立的媒体程序；*args 把参数列表展开，每个元素仍是独立参数。
        child = await asyncio.create_subprocess_exec(
            command, *args, pass_fds=pass_fds, stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
    except OSError as exc:
        raise ToolError("validation_error", f"{command} 未安装或不可执行，请安装 FFmpeg（含 FFprobe）并检查 PATH") from exc
    # 子进程分多次输出字节，用可增长的字节数组收集这些片段。
    data = bytearray()
    try:
        # 限制探测 JSON 和编码器列表的大小，避免恶意或损坏文件耗尽内存。
        # 每次最多读取 64 KiB；读到空字节串表示输出已经结束。
        while chunk := await child.stdout.read(65536):
            data.extend(chunk)
            if len(data) > 4 * 1024 * 1024:
                raise ToolError("validation_error", f"{command} 输出超过大小限制")
        # 等待进程给出退出码。FFmpeg 和 FFprobe 用 0 表示成功。
        if await child.wait() != 0:
            raise ToolError("validation_error", f"{command} 执行失败，请检查输入文件、编码器和可用磁盘空间")
    finally:
        if child.returncode is None:
            try:
                child.kill()
            except ProcessLookupError:
                pass
            # 丢弃已排队的数据后再 wait，防止满管道阻塞子进程回收。
            await child.communicate()
    return bytes(data)


def optional_string(value):
    """FFprobe 的可选字符串缺失、为空或类型不对时，统一返回空值。"""
    return value if isinstance(value, str) and value else None


def enabled_flag(value):
    """disposition 标志约定为数字 1；JSON 布尔值不是数字标志。"""
    return type(value) in (int, float) and value == 1


def parse_probe(raw):
    """按 FFprobe 的索引保留首条非封面视频轨，以及所有音频和字幕轨。"""
    try:
        # FFprobe 输出 JSON 文本，这一步把它解析为可按字段访问的 Python 对象。
        obj = json.loads(raw)
        if not isinstance(obj, dict) or not isinstance(obj.get("streams"), list) or not isinstance(obj.get("format", {}), dict):
            raise ValueError()
        # 列表保留轨道顺序；集合记录见过的编号，方便发现重复编号。
        tracks, indices = [], set()
        for track in obj["streams"]:
            if not isinstance(track, dict):
                raise ValueError()
            idx = track["index"]
            if type(idx) is not int or idx < 0 or idx in indices:
                raise ValueError()
            indices.add(idx)
            tags = track.get("tags")
            # 轨道标志记录默认音轨、强制字幕以及是否为封面图片等信息。
            flags = track.get("disposition")
            tracks.append(dict(index=idx, type=optional_string(track.get("codec_type")),
                               codec=optional_string(track.get("codec_name")), pixel_format=optional_string(track.get("pix_fmt")),
                               tags=tags if isinstance(tags, dict) else {},
                               flags=flags if isinstance(flags, dict) else {},
                               profile=optional_string(track.get("profile")),
                               sample_rate=optional_string(track.get("sample_rate")),
                               channels=track.get("channels") if type(track.get("channels")) is int else None,
                               channel_layout=optional_string(track.get("channel_layout")),
                               extradata=optional_string(track.get("extradata"))))
        # 封面有时也被标为视频轨，因此跳过 attached_pic，再取第一条真正的视频轨。
        video = next(t for t in tracks if t["type"] == "video" and not enabled_flag(t["flags"].get("attached_pic")))
    except (KeyError, ValueError, TypeError, StopIteration) as exc:
        raise ToolError("validation_error", "视频探测失败，请检查视频文件和 FFprobe") from exc
    try:
        raw_duration = obj.get("format", {}).get("duration")
        # FFprobe 通常返回数字字符串，不能将 true 当作 1 秒。
        duration = float(raw_duration) if type(raw_duration) in (str, int, float) else 0
    except (TypeError, ValueError, OverflowError):
        duration = 0
    return (video, [t for t in tracks if t["type"] == "audio"], [t for t in tracks if t["type"] == "subtitle"],
            math.ceil(duration) if 0 < duration <= 2**53 - 1 else None)


async def inspect_video(file):
    """在探测前后核对文件，为上传预检和转换共用同一份兼容性计划。"""
    file.revalidate()
    # FFprobe 从已核验的句柄读取，路径被替换也不会让子进程打开另一个文件。
    with file.open() as stream:
        fd = stream.fileno()
        try:
            raw = await run_process("ffprobe", "-v", "error", "-protocol_whitelist", "file", "-show_data", "-show_entries",
                                    "format=duration:stream=index,codec_type,codec_name,pix_fmt,profile,sample_rate,channels,channel_layout,extradata:stream_tags:stream_disposition",
                                    "-of", "json", f"/dev/fd/{fd}", pass_fds=(fd,))
        except ToolError as error:
            if "未安装或不可执行" in error.message:
                raise
            # 工具只暴露固定诊断，媒体名称和 FFprobe 的原始错误不进入回复。
            raise ToolError("validation_error", "视频探测失败，请检查视频文件和 FFprobe") from error
    file.revalidate()
    video, audio, subs, duration = parse_probe(raw)
    container = file.real_path.suffix.lower()[1:]
    if container not in ("mp4", "webm", "mkv"):
        container = "unknown"
    # copy 表示直接复制压缩后的数据；重新编码才会耗费较多 CPU 时间。
    video_copy = video["codec"] == "h264" and video["pixel_format"] == "yuv420p"
    video["encoder"] = "copy" if video_copy else "libx264"
    for track in audio:
        track["encoder"] = "copy" if track["codec"] == "aac" else "aac"
    for track in subs:
        track["encoder"] = "mov_text"
    tracks = [video, *audio, *subs]
    # 多个轨道可能共用编码器，按首次出现的顺序去重就能得到安装检查清单。
    encoders = list(dict.fromkeys(t["encoder"] for t in tracks if t["encoder"] != "copy"))
    plan = dict(video_mode="copy" if video_copy else "transcode",
                audio_modes=["copy" if t["encoder"] == "copy" else "transcode" for t in audio],
                subtitle_modes=["transcode"] * len(subs), required_encoders=encoders)
    reasons = []
    # 图像字幕保存的是图片，无法直接用文本字幕编码器写入 MP4。
    for t in subs:
        if t["codec"] in ("hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle", "xsub"):
            reasons.append(f"不支持图像字幕：轨道 {t['index']}（{t['codec']}），请先处理字幕后重试")
            plan = None
            break
    if container not in ("mp4", "webm"):
        reasons.append("视频容器需要转换为网站支持的 MP4")
    if container == "mp4" and plan:
        if not video_copy and video["codec"] != "hevc":
            reasons.append(f"视频轨道 {video['index']} 需要转换为 H.264/yuv420p（当前 {video['codec'] or '未知编码'}/{video['pixel_format'] or '未知像素格式'}）")
        for t in audio:
            if t["encoder"] != "copy":
                reasons.append(f"音频轨道 {t['index']} 需要转换为 AAC（当前 {t['codec'] or '未知编码'}）")
        for t in subs:
            if t["codec"] != "mov_text":
                reasons.append(f"字幕轨道 {t['index']} 需要转换为 mov_text（当前 {t['codec'] or '未知编码'}）")

    def summary(track):
        """对外只公开用于选轨的字段，不传递 FFprobe 的完整元数据。"""
        tags = track["tags"]
        return dict(index=track["index"], codec=track["codec"],
                    language=tags.get("language") if isinstance(tags.get("language"), str) else None,
                    title=tags.get("title") if isinstance(tags.get("title"), str) else None)

    inspection = dict(path=str(file.requested), duration_seconds=duration, container=container,
                      video={k: video[k] for k in ("index", "codec", "pixel_format")},
                      audio_tracks=list(map(summary, audio)), subtitle_tracks=list(map(summary, subs)),
                      compatibility=dict(accepted=not reasons, reasons=reasons, conversion_required=bool(reasons)),
                      conversion_plan=plan, identity=identity(file.original))
    return inspection, tracks


def conversion_args(input_path, tracks, tmp):
    """逐轨设置编码器和轨道标志，并保留输入的章节及通用元数据。"""
    args = ["-nostdin", "-hide_banner", "-loglevel", "error", "-nostats", "-n", "-protocol_whitelist", "file", "-i", input_path]
    for t in tracks:
        args.extend(["-map", f"0:{t['index']}"])
    # 输出视频、音频、字幕分别从 0 编号，例如 a:1 代表第二条输出音轨。
    counts = {"v": 0, "a": 0, "s": 0}
    for t in tracks:
        key = t["type"][0]
        target = f"{key}:{counts[key]}"
        counts[key] += 1
        args.extend([f"-c:{target}", t["encoder"]])
        if t["encoder"] == "libx264":
            args.extend(["-crf", "20", "-preset", "medium", "-pix_fmt", "yuv420p",
                         "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2"])
        if key == "v":
            args.extend(["-tag:v:0", "avc1"])
        if t["encoder"] == "aac":
            args.extend([f"-b:{target}", "192k"])
        flags = "+".join(k for k, v in t["flags"].items() if enabled_flag(v) and k != "attached_pic")
        args.extend([f"-disposition:{target}", flags or "0"])
    return [*args, "-map_metadata", "0", "-map_chapters", "0", "-movflags", "+faststart+use_metadata_tags", str(tmp)]


def audio_configuration(track):
    """读取 AAC-LC 标准声道配置，避免仅比较 FFprobe 显示的声道数。"""
    if track["codec"] != "aac" or track["profile"] != "LC":
        return None
    dump = track["extradata"] or ""
    first = re.search(r"(?m)^\s*00000000:\s*([0-9a-fA-F]{4})", dump)
    if first is None:
        return None
    config = int(first[1], 16)
    object_type, frequency, channels = config >> 11, (config >> 7) & 15, (config >> 3) & 15
    # 声道码 0 使用额外的 PCE 描述，切轨时即使标称声道数相同也可能更换配置。
    if object_type != 2 or frequency >= 13 or not 1 <= channels <= 6:
        return None
    if not track["sample_rate"] or not track["channels"] or not track["channel_layout"]:
        return None
    return (frequency, channels, track["sample_rate"], track["channels"], track["channel_layout"])


def needs_audio_normalization(tracks):
    """只有多音轨且缺少一致、可切换的 AAC 配置时才安排自动转换。"""
    audio = [t for t in tracks if t["type"] == "audio"]
    if len(audio) < 2:
        return False
    baseline = audio_configuration(audio[0])
    return baseline is None or any(audio_configuration(t) != baseline for t in audio[1:])


def video_copy_args(input_path, tracks, tmp):
    """可播放的 MP4 保留视频、字幕和章节，只重新编码音频。"""
    args = ["-nostdin", "-hide_banner", "-loglevel", "error", "-nostats", "-n", "-protocol_whitelist", "file", "-i", input_path,
            "-map", "0", "-c", "copy", "-c:a", "aac"]
    if tracks[0]["codec"] == "hevc":
        args.extend(["-tag:v:0", "hvc1"])
    return [*args, "-map_metadata", "0", "-map_chapters", "0", "-movflags", "+faststart+use_metadata_tags", str(tmp)]


async def normalize_audio(file, config, inspected, tracks):
    """按网站 HLS 的规则统一音轨，校验输出后才交给上传流程。"""
    audio = [t for t in tracks if t["type"] == "audio"]
    surround = all((t["channels"] or 0) >= 6 for t in audio)
    channels, layout, bitrate = ("6", "5.1", "256k") if surround else ("2", "stereo", "192k")
    keep_video = inspected["container"] == "mp4" and (
        tracks[0]["encoder"] == "copy" or tracks[0]["codec"] == "hevc")
    if not keep_video and inspected["conversion_plan"] is None:
        raise ToolError("validation_error", inspected["compatibility"]["reasons"][0])
    encoders = ["aac"] if keep_video else list(dict.fromkeys([*inspected["conversion_plan"]["required_encoders"], "aac"]))
    adjusted = [dict(t, encoder="aac") if t["type"] == "audio" else t for t in tracks]

    def arguments(source, tmp):
        """在全体音轨上应用同一采样率、AAC 档次和声道布局。"""
        args = video_copy_args(source, tracks, tmp) if keep_video else conversion_args(source, adjusted, tmp)
        options = ["-profile:a", "aac_low", "-ar:a", "48000", "-ac:a", channels,
                   "-channel_layout:a", layout, "-b:a", bitrate]
        for index, track in enumerate(audio):
            label = optional_string(track["tags"].get("title")) or optional_string(track["tags"].get("handler_name"))
            if label:
                options.extend([f"-metadata:s:a:{index}", f"handler_name={label}"])
        return [*args[:-1], *options, args[-1]]

    async def verify(path, root):
        """从转换后的文件重读全部音轨，拒绝轨道缺失或编码不一致的结果。"""
        output = check_file(path, [root])
        verified, produced = await inspect_video(output)
        new_audio = [t for t in produced if t["type"] == "audio"]
        expected = [(t["tags"].get("language", "und") or "und", enabled_flag(t["flags"].get("default"))) for t in audio]
        actual = [(t["tags"].get("language", "und") or "und", enabled_flag(t["flags"].get("default"))) for t in new_audio]
        if (not verified["compatibility"]["accepted"] or needs_audio_normalization(produced)
                or len(new_audio) != len(audio) or actual != expected
                or any(t["sample_rate"] != "48000" or t["channels"] != int(channels) for t in new_audio)):
            raise ToolError("validation_error", "自动转换后的音轨数量、标签或编码配置校验失败，已停止上传")
        output.revalidate()

    return await generate_mp4(file, config, encoders, arguments, verify)


async def convert(file, config):
    """显式转换按预检计划生成单独的 MP4 文件。"""
    inspected, tracks = await inspect_video(file)
    plan = inspected["conversion_plan"]
    if not plan:
        raise ToolError("validation_error", inspected["compatibility"]["reasons"][0])

    def arguments(source, tmp):
        """复用手动转换的选轨规则。"""
        return conversion_args(source, tracks, tmp)

    generated = await generate_mp4(file, config, plan["required_encoders"], arguments)
    return dict(output_path=str(generated.real_path), duration_seconds=inspected["duration_seconds"],
                identity=identity(generated.original), source_identity=identity(file.original))


async def generate_mp4(file, config, needed, arguments, verify=None):
    """先写临时文件，校验后原子发布并登记，任何情况下都保留来源。"""
    if needed:
        listing = await run_process("ffmpeg", "-hide_banner", "-encoders")
        available = re.findall(r"^\s*[VAS][A-Z.]{5}\s+(\S+)\s", listing.decode(errors="replace"), re.M)
        if set(needed) - set(available):
            raise ToolError("validation_error", "FFmpeg 缺少所需编码器，请安装完整 FFmpeg 后重试")
    root = generated_root(config)
    output = root / f"{uuid4()}.mp4"
    tmp = root / f".{uuid4()}.tmp.mp4"
    file.revalidate()
    try:
        with file.open() as stream:
            fd = stream.fileno()
            await run_process("ffmpeg", *arguments(f"/dev/fd/{fd}", tmp), pass_fds=(fd,))
        generated_root(config)
        if not stat.S_ISREG(tmp.lstat().st_mode):
            raise ToolError("file_changed")
        if verify is not None:
            await verify(tmp, root)
        file.revalidate()
        # 硬链接发布具有排他性，遇到同名文件会失败，绝不会覆盖已有视频。
        os.link(tmp, output, follow_symlinks=False)
    finally:
        generated_root(config)
        tmp.unlink(missing_ok=True)
    try:
        return record_generated(output, file, config)
    except (OSError, ToolError) as exc:
        raise ToolError("file_changed", f"视频转换已完成，但生成文件登记失败，请保留并检查：{output}") from exc
