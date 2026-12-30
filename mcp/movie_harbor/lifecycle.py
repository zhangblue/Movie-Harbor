"""管理电影、剧集及单集的访问范围与生命周期，保留每一步已确认的版本。"""

import re

from .client import website_error
from .common import ToolError, result
from .content_api import parse_episode_envelope, parse_seasons


# 路由、状态与摘要都从固定表取值，调用者只需传业务参数。
_ACTIONS = {"draft": "draft", "published": "publish", "archived": "archive"}
_LABELS = {"draft": "草稿", "published": "已发布", "archived": "已归档"}
_UUID = re.compile(r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}")
_REASONS = {
    "name": "缺少名称",
    "video": "缺少可访问且受支持的视频",
    "episodes": "至少需要一集已发布的单集，且该集的视频可访问、格式受支持",
}


def _positive_version(value):
    """与原接口保持一致，只接受正安全整数，布尔值也须排除。"""
    return type(value) is int and 0 < value <= 2**53 - 1


def _invalid_input(message="参数无效，请按工具声明提供参数。"):
    """使用固定错误文本，避免回显请求携带的信息。"""
    return ToolError("invalid_parameters", message)


def _target(raw, mode):
    """校验单次操作或批次条目的所有字段，把 UUID 转为后端使用的小写。"""
    if not isinstance(raw, dict):
        raise _invalid_input()
    kind = raw.get("content_type")
    kinds = ("movie", "series") if mode == "visibility" else ("movie", "series", "episode")
    if kind not in kinds:
        raise _invalid_input()

    # 单集必须提供完整层级，顶层影片只需自身标识。
    id_keys = ["content_id"]
    if kind == "episode":
        id_keys += ["series_id", "season_id"]
    keys = set(id_keys) | {"version", "content_type"}
    if mode == "batch":
        if kind == "episode":
            keys.add("series_version")
    else:
        keys.update(("confirmed", "visibility" if mode == "visibility" else "target_status"))
        if raw.get("confirmed") is not True:
            raise _invalid_input()
    if raw.keys() != keys or not _positive_version(raw["version"]):
        raise _invalid_input()
    if "series_version" in keys and not _positive_version(raw["series_version"]):
        raise _invalid_input()
    if mode == "visibility" and raw["visibility"] not in ("public", "private"):
        raise _invalid_input()
    if mode == "transition" and raw["target_status"] not in tuple(_ACTIONS):
        raise _invalid_input()

    # 复制输入，保证后续批量排序和版本传递不会修改调用方原始清单。
    parsed = raw.copy()
    for key in id_keys:
        if not isinstance(raw[key], str) or not _UUID.fullmatch(raw[key]):
            raise _invalid_input()
        parsed[key] = raw[key].lower()
    return parsed


def _path(target):
    """根据已校验的内容类型构造固定的管理接口路径。"""
    if target["content_type"] == "season":
        return f'/api/admin/series/{target["series_id"]}/seasons/{target["content_id"]}'
    if target["content_type"] == "episode":
        return (f'/api/admin/series/{target["series_id"]}/seasons/{target["season_id"]}'
                f'/episodes/{target["content_id"]}')
    collection = "movies" if target["content_type"] == "movie" else "series"
    return f'/api/admin/{collection}/{target["content_id"]}'


def _snapshot(raw, expected_id, field):
    """从后端回执读取目标、版本与指定状态字段，丢弃其余数据。"""
    if not isinstance(raw, dict) or raw.get("id") != expected_id or not _positive_version(raw.get("version")):
        raise ToolError("invalid_response")
    value = raw.get(field)
    if field == "is_private":
        if type(value) is not bool:
            raise ToolError("invalid_response")
    elif value not in tuple(_ACTIONS):
        raise ToolError("invalid_response")
    return {"id": expected_id, "version": raw["version"], field: value}


def _check_version(current, expected):
    """拒绝已过期的确认请求，防止覆盖调用者尚未查看的修改。"""
    if current != expected:
        raise ToolError("version_conflict", status=409)


def _lifecycle_snapshot(raw, target):
    """单集额外验证所属剧、季与封装字段，返回状态机所需的最少字段。"""
    if target["content_type"] != "episode":
        return _snapshot(raw, target["content_id"], "status")
    envelope = parse_episode_envelope(raw, target["series_id"], target["season_id"], target["content_id"])
    snap = _snapshot(envelope["episode"], target["content_id"], "status")
    snap["series_version"] = envelope["series_version"]
    return snap


def _consistent(previous, observed):
    """只有版本前进或同版本同状态的回查结果，才能作为当前状态报告。"""
    delta = observed["version"] - previous["version"]
    if delta < 0:
        return False
    if "series_version" in previous and observed["series_version"] - previous["series_version"] < delta:
        return False
    field = "is_private" if "is_private" in previous else "status"
    return delta > 0 or observed[field] == previous[field]


async def _write_failure(error, target, previous, read_latest, partial=False):
    """写入异常时回查同一 UUID 一次，并把归档已完成等事实保留到工具错误中。"""
    # 出现未分类的传输异常时，请求可能已经提交。按未知处理，避免丢失恢复证据或泄露底层诊断。
    if not isinstance(error, ToolError):
        error = ToolError("write_result_unknown")
    rejected = error.status is not None and 400 <= error.status < 500
    if rejected and error.code == "response_too_large":
        # 即便响应体超过限制，仍可根据 HTTP 状态确认写入被拒绝。
        error = website_error(error.status, None, "")
    if rejected and not partial:
        raise error

    latest = None
    if not rejected:
        try:
            observed = await read_latest()
            if _consistent(previous, observed):
                latest = observed
        except Exception:
            # 回查失败时公开空值，避免把写前版本误当成当前版本。
            pass

    details = {key: target[key] for key in ("content_type", "content_id", "series_id", "season_id") if key in target}
    details.update(commit_status="not_committed" if rejected else "unknown",
                   last_confirmed_version=previous["version"], current_version=latest["version"] if latest else None)
    if "is_private" in previous:
        details["last_confirmed_visibility"] = "private" if previous["is_private"] else "public"
        details["current_visibility"] = ("private" if latest["is_private"] else "public") if latest else None
    else:
        # 单集的父版本也会变化，恢复时需要一起交给调用者。
        for key in ("status", "series_version"):
            if key in previous:
                details["last_confirmed_" + key] = previous[key]
                details["current_" + key] = latest[key] if latest else None

    message = "按 UUID 回查未取得可信的当前状态，写入结果待确认。"
    if latest:
        message = "已按 UUID 回查当前内容，仍无法确认本次写入是否提交。"
    if rejected:
        details["cause_code"] = error.code
        message = "转草稿请求已被拒绝。" + str(error)
    if partial:
        raise ToolError("partial_transition", "已确认归档。" + message, details)
    code = "invalid_response" if error.code == "invalid_response" else "write_result_unknown"
    raise ToolError(code, message, details)


async def set_visibility(args, ctx):
    """先读后写电影或整剧的公开范围，同范围请求直接返回。"""
    target = _target(args, "visibility")
    path = _path(target)
    private = target["visibility"] == "private"

    async def read():
        """初次读取和失败回查使用相同路径与身份校验。"""
        return _snapshot(await ctx.client.json("GET", path), target["content_id"], "is_private")

    current = await read()
    _check_version(current["version"], target["version"])
    changed = current["is_private"] != private
    if changed:
        try:
            body = {"version": current["version"], "is_private": private}
            raw = await ctx.client.json("PUT", path + "/privacy", body)
            updated = _snapshot(raw, current["id"], "is_private")
            if updated["is_private"] != private or updated["version"] != current["version"] + 1:
                raise ToolError("invalid_response")
            current = updated
        except Exception as error:
            # CancelledError 是 BaseException，用户取消仍会立即向上传递。
            await _write_failure(error, target, current, read)
    scope = "私密" if private else "公开"
    action = "search_movies" if target["content_type"] == "movie" else "get_series_structure"
    return result({"content_type": target["content_type"], "content_id": current["id"],
                   "visibility": target["visibility"], "version": current["version"], "next_actions": [action]},
                  f"访问范围已改为{scope}。" if changed else f"访问范围已是{scope}，无需重复更新。")


def _steps(current, target):
    """把目标状态展开成后端允许的操作顺序。"""
    if current == target:
        return []
    if current == "draft" and target == "archived":
        raise ToolError("invalid_transition", "草稿不能直接归档。")
    if current == "published" and target == "draft":
        return ["archived", "draft"]
    return [target]


async def transition(args, ctx, expected_series_version=None):
    """执行一次显式确认的状态转换，供单项、批量和字幕工具复用。"""
    target = _target(args, "transition")
    path = _path(target)
    parent = None
    if target["content_type"] == "episode":
        # 写入单集前先确认父剧的版本和季层级，避免选中其他剧集。
        raw = await ctx.client.json("GET", "/api/admin/series/" + target["series_id"])
        parent = _snapshot(raw, target["series_id"], "status")
        seasons = parse_seasons(raw.get("seasons"))
        if expected_series_version is not None:
            _check_version(parent["version"], expected_series_version)

    initial = _lifecycle_snapshot(await ctx.client.json("GET", path), target)
    if parent is not None:
        member = any(season["id"] == target["season_id"] and
                     any(ep["id"] == target["content_id"] for ep in season["episodes"]) for season in seasons)
        if not member or initial["series_version"] != parent["version"]:
            raise ToolError("invalid_response")
    _check_version(initial["version"], target["version"])
    return await transition_from_snapshot(ctx, target, initial, parent)


async def transition_from_snapshot(ctx, target, initial, parent=None):
    """从已核验的快照执行状态转换，删季时避免为每集重新加载整剧。"""
    path = _path(target)

    async def read():
        """写入异常时仅回查同一层级和身份。"""
        return _lifecycle_snapshot(await ctx.client.json("GET", path), target)

    current = initial
    through = []
    for state in _steps(initial["status"], target["target_status"]):
        # 每步使用上一次已确认的实际版本，包含单集对应的父版本。
        body = {key: current[key] for key in ("version", "series_version") if key in current}
        try:
            raw = await ctx.client.json("POST", path + "/" + _ACTIONS[state], body)
            updated = _lifecycle_snapshot(raw, target)
            if updated["status"] != state or any(updated[key] != value + 1 for key, value in body.items()):
                raise ToolError("invalid_response")
        except Exception as error:
            if state == "published" and isinstance(error, ToolError) and error.code == "validation_error":
                reasons = [reason for field, reason in _REASONS.items() if field in error.fields]
                if reasons:
                    raise ToolError(error.code, "发布条件未满足：" + "，".join(reasons) + "。") from None
            await _write_failure(error, target, current, read, bool(through))
        through.append(state)
        current = updated

    # 发布单集后，父剧仍处于草稿时只建议调用者单独确认。
    suggest_parent = current["status"] == "published" and parent is not None and parent["status"] == "draft"
    data = {"content_type": target["content_type"], "content_id": current["id"], "previous_status": initial["status"],
            "transitioned_through": through, "status": current["status"], "version": current["version"],
            "next_actions": ["transition_content_lifecycle"] if suggest_parent else []}
    if "series_version" in current:
        data["series_version"] = current["series_version"]
    label = _LABELS[current["status"]]
    summary = f"内容状态已转换为{label}。" if through else f"内容状态已为{label}，无需重复转换。"
    return result(data, summary + ("父剧集仍需单独确认发布。" if suggest_parent else ""))


async def batch_publish(args, ctx):
    """整批校验清单后按单集先于整剧的顺序发布，结果恢复到调用者提供的顺序。"""
    if (not isinstance(args, dict) or args.keys() != {"confirmed", "items"} or args["confirmed"] is not True
            or not isinstance(args["items"], list) or not 1 <= len(args["items"]) <= 20):
        raise _invalid_input()
    items = [_target(raw, "batch") for raw in args["items"]]
    seen = set()
    series_versions = {}
    for item in items:
        identity = (item["content_type"], item["content_id"])
        if identity in seen:
            raise _invalid_input("批量发布清单中不可重复指定同一内容。")
        seen.add(identity)
        if item["content_type"] == "movie":
            continue
        # 整剧与其单集要从同一已确认父版本开始，拒绝互相冲突的清单。
        parent_id = item.get("series_id", item["content_id"])
        version = item.get("series_version", item["version"])
        if series_versions.setdefault(parent_id, version) != version:
            raise _invalid_input("同一剧集及其单集必须使用一致的父剧版本。")

    rows = [None] * len(items)
    for index, item in sorted(enumerate(items), key=lambda row: row[1]["content_type"] == "series"):
        identity = {key: item[key] for key in ("content_type", "content_id", "series_id", "season_id") if key in item}
        version = item["version"]
        if item["content_type"] == "series":
            version = series_versions[item["content_id"]]
        try:
            # 调用单项流程，保留写前检查、幂等和回查的整套语义。
            response = await transition({**identity, "version": version, "target_status": "published", "confirmed": True},
                                        ctx, series_versions.get(item.get("series_id")))
            data = response["structuredContent"]
            if item["content_type"] == "episode":
                series_versions[item["series_id"]] = data["series_version"]
            rows[index] = {**identity, "outcome": "published" if data["transitioned_through"] else "already_published",
                           "result": data}
        except ToolError as error:
            row = {**identity, "outcome": "failed", "code": error.code, "message": str(error)}
            if error.details.get("commit_status") == "unknown":
                for key in ("commit_status", "current_status", "current_version"):
                    row[key] = error.details[key]
            rows[index] = row
    published = sum(row["outcome"] == "published" for row in rows)
    failed = sum(row["outcome"] == "failed" for row in rows)
    return result({"items": rows}, f"已发布 {published} 项，已是发布状态 {len(rows)-published-failed} 项，失败 {failed} 项。")


HANDLERS = {
    "set_content_visibility": set_visibility,
    "transition_content_lifecycle": transition,
    "batch_publish_content": batch_publish,
}
