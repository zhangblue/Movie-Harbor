"""媒体工具入口：本地预检、远端草稿检查、一次性上传和结果复核。"""
import asyncio
import json
import os
from datetime import datetime
from functools import partial
from pathlib import Path

from .common import ToolError, result, tool_progress
from .content_api import identifier, media, nullable, number, obj, parse_content, parse_episode_envelope, require, status
from .media_files import check_file, check_poster, delete_generated, generated_root
from .media_video import convert, inspect_video, needs_audio_normalization, normalize_audio


def confirmed(args):
    """写入与转换都要求调用方明确提供 JSON 布尔值 true。"""
    if args.get("confirmed") is not True:
        raise ToolError("validation_error", "此操作需要明确确认")


def local_result(data):
    """本地检查没有后端消息，用同一份数据生成文本及结构化结果。"""
    return result(data, json.dumps(data, ensure_ascii=False, separators=(",", ":")))


async def inspect(args, ctx):
    """读取允许目录中的视频，返回轨道、兼容性、时长和文件身份。"""
    file = check_file(args["path"], ctx.config.allowed_roots)
    inspection, _ = await inspect_video(file)
    return local_result(inspection)


async def poster(args, ctx):
    """仅检查海报文件的基本结构和实际类型。"""
    _, checked = check_poster(args["path"], ctx.config.allowed_roots)
    return local_result(checked)


async def convert_video(args, ctx):
    """确认后生成单独的 MP4 文件，并登记可安全删除的身份。"""
    confirmed(args)
    file = check_file(args["path"], ctx.config.allowed_roots)
    return local_result(await convert(file, ctx.config))


async def delete_video(args, ctx):
    """仅清理当前身份与私有登记册匹配的输出。"""
    await asyncio.to_thread(delete_generated, args["path"], ctx.config)
    return local_result({"path": args["path"], "deleted": True})


async def stage(args, ctx):
    """向暂存端点上传通过预检的海报，返回后续创建草稿所需令牌。"""
    confirmed(args)
    file, _ = check_poster(args["path"], ctx.config.allowed_roots)
    # await 等待网站接收海报。obj 检查回执是 JSON 对象，后面才能按字段读取。
    raw = obj(await ctx.client.upload("/api/admin/media/posters/stage", {}, file))
    token = raw.get("token")
    require(isinstance(token, str) and token.strip())
    # 暂存接口返回最终保存的格式、大小和有效期，后续创建内容只使用该令牌。
    require(raw.get("format") in ("png", "jpeg", "webp"))
    require(type(raw.get("byte_size")) is int and raw["byte_size"] >= 0)
    expiry = raw.get("expires_at")
    try:
        require(isinstance(expiry, str) and "T" in expiry
                and datetime.fromisoformat(expiry.replace("Z", "+00:00")).tzinfo is not None)
    except ValueError as exc:
        raise ToolError("invalid_response") from exc
    return result(dict(staged_poster_token=token.strip(), format=raw["format"], byte_size=raw["byte_size"],
                       expires_at=expiry, next_actions=["create_movie", "create_series"]),
                  "海报已暂存，请在有效期内显式创建内容。")


async def poster_snapshot(client, path, content_id):
    """海报只需要核对内容 UUID、状态、版本和可空的媒体槽位。"""
    raw = obj(await client.json("GET", path))
    require(identifier(raw.get("id")) == content_id)
    return dict(id=content_id, version=number(raw.get("version")), status=status(raw.get("status")),
                poster=nullable(raw, "poster", media))


def slot_id(slot):
    """对比 UUID 前统一小写，空槽保留为 None。"""
    return slot["id"].lower() if slot else None


def validate_upload(raw, file, previous, version, series_version=None):
    """核对服务端创建了新资产、保存了本文件，并恰好推进一次版本。"""
    raw = obj(raw)
    asset_id = identifier(raw.get("id")).lower()
    require(asset_id != slot_id(previous) and raw.get("mime_type") == file.mime_type
            and type(raw.get("byte_size")) is int and raw["byte_size"] == file.size
            and number(raw.get("version")) == version + 1)
    data = dict(media_id=asset_id, mime_type=file.mime_type, byte_size=file.size, version=raw["version"])
    if series_version is not None:
        require(number(raw.get("series_version")) == series_version + 1)
        data["series_version"] = raw["series_version"]
    return data


UNCERTAIN = {"network_error", "timeout", "response_too_large", "server_error", "write_result_unknown"}


async def set_poster(args, ctx):
    """为指定草稿补传或替换海报，对可能已提交的异常只做一次只读回查。"""
    confirmed(args)
    file, checked = check_poster(args["path"], ctx.config.allowed_roots)
    kind, content_id = args["content_type"], args["content_id"].lower()
    target = ("movies" if kind == "movie" else "series") + "/" + content_id
    path = "/api/admin/" + target
    current = await poster_snapshot(ctx.client, path, content_id)
    if current["version"] != args["version"]:
        raise ToolError("version_conflict")
    if current["status"] != "draft":
        raise ToolError("validation_error", "只有草稿可以补传或替换海报，请先显式调用 transition_content_lifecycle 转为草稿。")
    version = current["version"]
    try:
        raw = await ctx.client.upload(f"/api/admin/media/{target}/poster?version={version}", {}, file)
        data = validate_upload(raw, file, current["poster"], version)
    except ToolError as exc:
        code = exc.code
        if code in UNCERTAIN or code == "media_replace_outcome_unknown":
            code = "write_result_unknown"
        elif code not in ("invalid_response", "media_replace_finalization_failed"):
            raise
        # 网络失败可能发生在数据库提交后。再次读取槽位，不重复上传。
        try:
            latest = await poster_snapshot(ctx.client, path, content_id)
        except Exception:
            latest = {}
        previous_id, current_id = slot_id(current["poster"]), slot_id(latest.get("poster"))
        # 仅后端的收尾失败码加上新槽位和正确版本，才能证明本次提交。
        committed = (code == "media_replace_finalization_failed" and latest.get("status") == "draft"
                     and latest.get("version") == version + 1 and current_id and previous_id != current_id)
        details = dict(content_type=kind, content_id=content_id, previous_poster_id=previous_id,
                       current_poster_id=current_id, previous_version=version, current_version=latest.get("version"),
                       commit_status="committed" if committed else "unknown")
        message = ("海报写入已提交，服务端报告收尾失败。" if committed else "无法确认本次海报写入是否提交。")
        raise ToolError(code, message, details) from exc
    action = "replaced" if current["poster"] else "added"
    return result(dict(content_type=kind, content_id=content_id, media_id=data["media_id"], version=data["version"],
                       format=checked["format"], byte_size=file.size, action=action, next_actions=["transition_content_lifecycle"]),
                  ("海报已替换。" if action == "replaced" else "海报已补传。") + "发布仍需单独确认。")


async def require_capacity(file, ctx):
    """查询完整的系统概览，用媒体卷的可用空间和预留空间判断能否上传本次视频。"""
    from .content_catalog import get_system_overview

    if file.size > 2**53 - 1:
        raise ToolError("declared_size_invalid")
    volume = {}
    try:
        overview = (await get_system_overview({}, ctx))["structuredContent"]
        if overview["volumes"]:
            volume = overview["volumes"][0]
    except ToolError as exc:
        if exc.code in {"auth_required", "forbidden", "rate_limited"}:
            raise
    available, reserve = volume.get("available_bytes"), volume.get("reserve_bytes")
    details = dict(file_bytes=file.size, available_bytes=available, reserve_bytes=reserve, shortfall_bytes=None)
    if available is None or reserve is None:
        raise ToolError("storage_capacity_unavailable", "无法确认媒体卷容量，已停止上传。", details)
    # 例如可用 10 GB、预留 2 GB 时，9 GB 的视频还差 1 GB 才能上传。
    shortfall = max(0, file.size + reserve - available)
    if shortfall or not volume["accepts_uploads"]:
        # JSON 客户端只能精确表示安全整数范围内的缺口。
        details["shortfall_bytes"] = shortfall if shortfall <= 2**53 - 1 else None
        raise ToolError("storage_space_low", "媒体卷暂不接受本次视频上传，请核对可用空间和预留空间。", details)


async def prepare_file(path, ctx, subtitle):
    """按工具类别检查本地文件，视频还要通过轨道兼容性与远端容量检查。"""
    root = ctx.config.generated_root
    # 先按原工具的方式消去路径中的 . 和 .. 来选择白名单，再由 check_file 核对真实文件。
    normalized = Path(os.path.normpath(path))
    generated = not subtitle and normalized.is_relative_to(root)
    file = check_file(path, [generated_root(ctx.config)] if generated else ctx.config.allowed_roots)
    preparation = None
    if subtitle:
        file.mime_type = {".vtt": "text/vtt", ".ssa": "text/x-ssa", ".ass": "text/x-ass"}.get(file.real_path.suffix.lower())
        if not file.mime_type:
            raise ToolError("validation_error", "字幕文件必须使用 .vtt、.ssa 或 .ass 扩展名")
        if file.size == 0 or file.size > 5 * 1024 * 1024:
            raise ToolError("validation_error", "字幕文件不能为空且不能超过 5 MiB")
    else:
        inspected, tracks = await inspect_video(file)
        if needs_audio_normalization(tracks):
            # 转换可能耗时，先把计划交给调用方核对草稿和版本，稍后按副本大小校验容量。
            preparation = inspected, tracks
        else:
            if not inspected["compatibility"]["accepted"] or inspected["container"] not in ("mp4", "webm"):
                raise ToolError("validation_error", "视频格式不符合网站要求，请先调用 convert_video 并单独确认转换")
            file.mime_type = "video/" + inspected["container"]
            file.revalidate()
            await require_capacity(file, ctx)
    return file, generated, preparation


async def notify_audio(step, message):
    """客户端请求进度时，在转换和上传各阶段主动发送说明。"""
    report = tool_progress.get()
    if report is not None:
        await report(step, 3, message)


async def read_target(args, kind, ctx, subtitle):
    """按完整层级读取目标，校验原始响应后才使用槽位和两级版本。"""
    if kind == "movie":
        content_id = args["movie_id"]
        raw = await ctx.client.json("GET", "/api/admin/movies/" + content_id)
        target = parse_content(kind, raw)
        require(target["id"] == content_id)
        series_version = None
    else:
        series, season, episode = (args[key] for key in ("series_id", "season_id", "episode_id"))
        path = f"/api/admin/series/{series}/seasons/{season}/episodes/{episode}"
        envelope = await ctx.client.json("GET", path)
        parsed = parse_episode_envelope(envelope, series, season, episode)
        target, series_version = parsed["episode"], parsed["series_version"]
        raw = envelope["episode"]
    if subtitle:
        # 缺失字段不能当作空槽，否则可能未经许可替换已有字幕。
        target["subtitle"] = nullable(raw, "subtitle", media)
    return target, series_version


async def upload(args, ctx, *, kind, subtitle=False, replace=False):
    """核对明确的首次上传/替换意图，上传一次并复核回执后才清理生成文件。"""
    if subtitle or replace:
        confirmed(args)
    if subtitle:
        replace = args.get("replace", False)
        args = {k: v.lower() if k.endswith("_id") else v for k, v in args.items()}
    file, generated, preparation = await prepare_file(args["path"], ctx, subtitle)
    target, series_version = await read_target(args, kind, ctx, subtitle)
    version = target["version"]
    if not subtitle and target["status"] == "archived":
        raise ToolError("validation_error", "目标已归档，请由管理员处理，MCP 不会恢复草稿")
    if not subtitle and target["status"] != "draft":
        raise ToolError("validation_error", "只有草稿内容可以上传或替换视频")
    # 网站当前版本与调用者看到的版本不同，说明期间有人修改过内容。
    if version != args["version"] or (subtitle and kind == "episode" and series_version != args["series_version"]):
        raise ToolError("version_conflict")
    field = "subtitle" if subtitle else "video"
    label = "字幕" if subtitle else "视频"
    existing = target[field]
    # existing 是原有文件的信息或 None；只有已有文件时，替换操作才有意义。
    if bool(existing) != replace:
        if subtitle:
            message = "目标已有字幕，替换须明确确认并设置 replace: true" if existing else "目标没有字幕，请作为首次上传确认"
        else:
            action = "replace" if existing else "upload"
            message = f"目标{'已有' if existing else '没有'}视频，请改用 {action}_{kind}_video"
        raise ToolError("validation_error", message)
    audio_normalized = preparation is not None
    if audio_normalized:
        await notify_audio(1, "检测到多音轨编码配置不兼容，正在生成兼容副本，原文件会保留。")
        upload_name = file.real_path.with_suffix(".mp4").name
        file = await normalize_audio(file, ctx.config, *preparation)
        generated = True
        file.mime_type = "video/mp4"
        file.upload_name = upload_name
        try:
            await require_capacity(file, ctx)
        except ToolError as exc:
            exc.details["retained_generated_path"] = str(file.real_path)
            raise
        await notify_audio(2, "多音轨转换和校验已完成，正在上传兼容副本。")
    transitioned = False
    if subtitle and target["status"] != "draft":
        from .lifecycle import transition
        # 确认下架前再看一次源文件，防止本地预检与远端状态转换之间发生替换。
        file.revalidate()
        change = dict(content_type=kind, content_id=target["id"], version=version, target_status="draft", confirmed=True)
        if kind == "episode":
            change.update(series_id=args["series_id"], season_id=args["season_id"])
        draft = (await transition(change, ctx, expected_series_version=series_version))["structuredContent"]
        require(draft.get("status") == "draft")
        version = number(draft.get("version"))
        series_version = number(draft.get("series_version")) if kind == "episode" else None
        transitioned = True
    collection = "movies" if kind == "movie" else "episodes"
    endpoint = f"/api/admin/media/{collection}/{target['id']}/{field}?version={version}"
    if series_version is not None:
        endpoint += f"&series_version={series_version}"
    try:
        raw = await ctx.client.upload(endpoint, {}, file)
        data = validate_upload(raw, file, existing, version, series_version)
    except Exception as exc:
        # 传输可能在提交后才报错。提示核对远端，绝不自动重发文件。
        code = exc.code if isinstance(exc, ToolError) else "network_error"
        code = "write_result_unknown" if code in UNCERTAIN else code
        details = {}
        if transitioned:
            details.update(last_confirmed_status="draft", last_confirmed_version=version)
            if series_version is not None:
                details["last_confirmed_series_version"] = series_version
        message = str(exc) if isinstance(exc, ToolError) else ""
        # 文件可能已提交。给出具体回查位置，避免调用者直接重复上传。
        review = ("请在管理后台打开目标电影或单集，核对已保存的字幕，再重新查询目标版本后决定是否重试。"
                  if subtitle else "请重新查询目标视频和版本。")
        if code in ("write_result_unknown", "invalid_response", "media_replace_outcome_unknown"):
            message = f"{label}写入结果待确认，{review}"
        elif subtitle and code in ("validation_error", "unsupported_media"):
            message = "字幕未通过校验，请选择有效的 UTF-8 WebVTT（.vtt）、SSA（.ssa）或 ASS（.ass）文件。"
        elif subtitle and code == "media_replace_finalization_failed":
            message = "服务端已提交字幕写入，但收尾失败，" + review
        if transitioned:
            message = "目标已转为草稿。" + message
        if generated:
            details["retained_generated_path"] = str(file.real_path)
            message += " 生成文件已保留，请核对目标后再决定是否重试。"
        raise ToolError(code, message, details) from exc
    data["id"] = target["id"]
    if not subtitle:
        # 只有回执完全一致才删除已登记的生成文件，原始媒体永远保留。
        data.update(audio_normalized=audio_normalized, generated_file_deleted=False,
                    retained_generated_path=None, next_actions=["transition_content_lifecycle"])
        if generated:
            try:
                await asyncio.to_thread(delete_generated, str(file.real_path), ctx.config)
                data["generated_file_deleted"] = True
            except (OSError, ToolError):
                data["retained_generated_path"] = str(file.real_path)
    prefix = "目标已转为草稿。" if transitioned else ""
    if audio_normalized:
        prefix += "已校验并统一多音轨编码，原文件已保留。"
    return result(data, prefix + label + ("已替换。" if replace else "已上传。") + "发布仍需单独确认。")


# 每个注册项保留原工具名称，两个视频入口显式区分空槽上传和永久替换。
HANDLERS = dict(inspect_video=inspect, validate_poster=poster, convert_video=convert_video,
                delete_generated_video=delete_video, stage_poster=stage, set_content_poster=set_poster)
for _kind in ("movie", "episode"):
    HANDLERS["upload_" + _kind + "_video"] = partial(upload, kind=_kind)
    HANDLERS["replace_" + _kind + "_video"] = partial(upload, kind=_kind, replace=True)
    HANDLERS["upload_" + _kind + "_subtitle"] = partial(upload, kind=_kind, subtitle=True)
