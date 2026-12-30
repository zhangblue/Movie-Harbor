"""预览并永久删除一个明确确认的内容目标，保留跨请求操作的进度。"""

from . import lifecycle
from .common import ToolError, result
from .content import exactly_one
from .content_api import number, obj, parse_seasons, require, string
from .contracts import validate_input


def _count(value):
    """拒绝缺失、负数和布尔值，避免低估删除影响或误认成功。"""
    require(type(value) is int and 0 <= value <= 2**53 - 1)
    return value


async def _preview(ctx, target, path):
    """核对后端影响统计与版本快照，生成只含已发布目标的转换清单。"""
    kind = target["content_type"]
    impact = obj(await ctx.client.json("GET", path + "/delete-impact"))
    name = string(impact.get("display_name" if kind in ("season", "episode") else "name"))
    require(bool(name.strip()))
    counts = {key: _count(impact.get(key)) for key in ("season_count", "episode_count", "media_count")}
    version = number(impact.get("version"))
    pending = []
    if kind == "season":
        # 季没有独立版本。只接受同一父版本中的目标季，避免确认后新增的单集被一起删除。
        raw = obj(await ctx.client.json("GET", "/api/admin/series/" + target["series_id"]))
        require(raw.get("id") == target["series_id"])
        lifecycle._check_version(number(raw.get("version")), version)
        season = exactly_one(parse_seasons(raw.get("seasons")), "id", target["content_id"])
        require(name == (season.get("name") or f"第 {season['number']} 季"))
        episodes = season["episodes"]
        require(counts["season_count"] == 1 and len(episodes) == counts["episode_count"])
        require(len({item["id"] for item in episodes}) == len(episodes))
        for item in episodes:
            if item["status"] == "published":
                identity = dict(content_type="episode", content_id=item["id"],
                                series_id=target["series_id"], season_id=season["id"])
                pending.append((identity, lifecycle._snapshot(item, item["id"], "status")))
    else:
        # 单集详情回执同时验证季和单集，整剧由后端在同一事务中级联处理。
        raw = await ctx.client.json("GET", path)
        snapshot = lifecycle._lifecycle_snapshot(raw, target)
        lifecycle._check_version(snapshot["version"], version)
        detail = raw["episode"] if kind == "episode" else raw
        require(name == detail.get("name"))
        # 整剧预览跨多次数据库读取，拒绝统计与详情层级不一致的快照。
        if kind == "series":
            seasons = parse_seasons(raw.get("seasons"))
            require(counts["season_count"] == len(seasons))
            require(counts["episode_count"] == sum(len(item["episodes"]) for item in seasons))
        else:
            require(counts["season_count"] == 0 and counts["episode_count"] == int(kind == "episode"))
        if snapshot["status"] == "published":
            pending.append((target, snapshot))
    return dict(**target, name=name, version=version, **counts, draft_count=len(pending)), pending


async def _remove(ctx, path, version, preview, drafted):
    """只发送一次版本化删除，区分明确拒绝、提交后清理失败和结果未知。"""
    try:
        receipt = obj(await ctx.client.json("DELETE", path, {"version": version}))
        count = _count(receipt.get("deleted_media_count"))
        require(count == preview["media_count"])
    except Exception as error:
        details = dict(stage="delete", content_type=preview["content_type"], content_id=preview["content_id"],
                       drafted_ids=drafted, last_confirmed_version=version)
        if isinstance(error, ToolError):
            if error.code == "media_delete_finalization_failed":
                raise ToolError(error.code, "内容记录已删除，但媒体清理失败。请检查存储，勿重复删除。",
                                dict(**details, commit_status="committed")) from None
            if error.status is not None and 400 <= error.status < 500:
                error.details.update(**details, commit_status="not_committed")
                raise
            details["cause_code"] = error.code
        raise ToolError("write_result_unknown", "删除结果待确认，请核对内容和媒体，勿自动重试。",
                        dict(**details, commit_status="unknown")) from None
    return result(dict(**preview, deleted=True, deleted_media_count=count),
                  f"已永久删除目标及 {count} 项关联媒体，删除前已将 {len(drafted)} 项转为草稿。")


async def delete_content(args, ctx):
    """默认只读预览，明确确认名称和版本后才按顺序执行下线与删除。"""
    # 即使内部直接调用也必须经过完整层级和确认参数校验。
    args = validate_input("delete_content", args)
    target = {key: args[key].lower() for key in ("content_type", "content_id", "series_id", "season_id") if key in args}
    path = lifecycle._path(target)
    preview, pending = await _preview(ctx, target, path)
    if args.get("confirmed") is not True:
        return result(dict(**preview, deleted=False),
                      f"仅预览。涉及 {preview['season_count']} 季、{preview['episode_count']} 集、"
                      f"{preview['media_count']} 项媒体。将自动归档并转草稿 {len(pending)} 项，永久删除不可恢复。")

    version = preview["version"]
    lifecycle._check_version(version, args["version"])
    if preview["name"] != args["confirmation_name"]:
        raise ToolError("confirmation_mismatch", "确认名称与当前目标不一致，请重新预览。")

    drafted = []
    for identity, snapshot in pending:
        # 逐集推进父版本，任何外部写入都会使下一步版本校验失败。
        season = target["content_type"] == "season"
        if season:
            snapshot["series_version"] = version
        try:
            response = await lifecycle.transition_from_snapshot(ctx, dict(**identity, target_status="draft"), snapshot)
        except ToolError as error:
            # 已归档等部分进度由生命周期处理器记录，此处只补充删除任务的进度。
            error.details.update(stage="transition", drafted_ids=drafted, failed_id=identity["content_id"],
                                 deletion_attempted=False)
            raise
        drafted.append(identity["content_id"])
        version = response["structuredContent"]["series_version" if season else "version"]

    return await _remove(ctx, path, version, preview, drafted)
