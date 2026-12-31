"""电影、剧集和题材查询，以及管理后台概览读取。"""

from urllib.parse import urlencode

from .common import ToolError, result
from .contracts import validate_output
from .content_api import array, parse_content, parse_genre, require


def trim(value):
    """与 JavaScript trim 一致，去掉字符串两端的空白和 BOM。"""
    return value.strip(" \t\n\v\f\r\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000\ufeff")


def nonempty(value):
    """去掉首尾空白后再次检查，防止把纯空格名称写入后台。"""
    value = trim(value)
    if not value:
        raise ToolError("validation_error")
    return value


def minutes(seconds):
    """展示分钟时按半分钟进位；已有视频最短显示一分钟。"""
    if seconds is None:
        return None
    # 整除 // 会舍弃余数，先加 30 秒就能让半分钟向上取整。
    return max(1, (seconds + 30) // 60)


async def search(kind, args, ctx):
    """从管理列表按名称找候选，保留所有同名项，供调用者选择。"""
    name = nonempty(args["name"])
    key = name.lower()
    movie = kind == "movie"
    path = "/api/admin/movies" if movie else "/api/admin/series"
    # await 会等到网站返回后再执行下一行；rows 是待检查的原始条目列表。
    response = await ctx.client.json("GET", path)
    rows = array(response)
    # matches 只保存命中的公开字段；精确匹配数量另外计数。
    exact_count = 0
    matches = []
    for row in rows:
        # 整页都要检查，即使某一项的名称没有命中。
        item = parse_content(kind, row)
        candidate = trim(item["name"]).lower()
        if key not in candidate:
            continue
        # 命中子串即可列为候选，只有整个名称一致才算精确匹配。
        exact = candidate == key
        if exact:
            exact_count += 1
        match = {"exact": exact, "has_poster": item["poster"] is not None}
        for field in ("id", "name", "year", "status", "version", "is_private"):
            match[field] = item[field]
        if "screen_info" in item and item["screen_info"] is not None:
            match["screen_info"] = item["screen_info"]
        if movie:
            # 网站存秒数，电影搜索结果展示整数分钟。
            match["duration_minutes"] = minutes(item["duration_seconds"])
            match["has_video"] = item["video"] is not None
        else:
            seasons = item["seasons"]
            match["season_count"] = len(seasons)
            episode_count = 0
            for season in seasons:
                episode_count += len(season["episodes"])
            match["episode_count"] = episode_count
        matches.append(match)

    # next_actions 是给调用者的下一步建议，搜索本身不会执行这些写操作。
    label = "电影" if movie else "剧集"
    if matches:
        actions = ["update_movie_metadata"] if movie else ["get_series_structure", "update_series_metadata"]
        summary = f"找到 {len(matches)} 个{label}候选，请明确选择后再操作。"
    else:
        actions = ["create_" + kind]
        summary = f"未找到{label}候选，可显式创建{label}草稿。"
    data = {
        "query": name,
        "normalized_name": key,
        "matches": matches,
        "exact_match_count": exact_count,
        "requires_selection": exact_count > 1,
        "next_actions": actions,
    }
    return result(data, summary)


async def search_movies(args, ctx):
    """按名称查询电影。"""
    return await search("movie", args, ctx)


async def search_series(args, ctx):
    """按名称查询整剧。"""
    return await search("series", args, ctx)


async def get_series_structure(args, ctx):
    """读取指定剧集的层级，归档后不再提示新增季集。"""
    series_id = args["series_id"].lower()
    response = await ctx.client.json("GET", "/api/admin/series/" + series_id)
    series = parse_content("series", response)
    # 回执的剧集 ID 必须和请求相同，才能安全地返回下一步操作用的季与单集 ID。
    require(series["id"] == series_id)
    seasons = series["seasons"]
    for season in seasons:
        # 将内部视频引用转换为公开的布尔值，同时补齐旧数据缺少的季名。
        season.setdefault("name", None)
        for episode in season["episodes"]:
            episode["has_video"] = episode.pop("video") is not None
    if series["status"] == "archived":
        actions = []
        summary = "剧集已归档，MCP 已停止创建季或单集；请由管理员处理。"
    else:
        actions = ["create_episode", "set_season_name"] if seasons else ["create_season"]
        summary = f"已读取剧集结构，共 {len(seasons)} 季。"
    data = dict(series_id=series_id, version=series["version"], status=series["status"],
                seasons=seasons, next_actions=actions)
    if series.get("screen_info") is not None:
        data["screen_info"] = series["screen_info"]
    return result(data, summary)


async def read_genres(ctx):
    """复用题材列表接口，并逐项筛出公开字段。"""
    response = await ctx.client.json("GET", "/api/admin/genres")
    genres = []
    for row in array(response):
        # 后台可以带额外字段。parse_genre 只复制题材工具允许公开的三个字段。
        genres.append(parse_genre(row))
    return genres


def same_genre(rows, name):
    """启用的唯一同名项可以复用；停用项由管理员处理。"""
    key = name.lower()
    exact = []
    for genre in rows:
        if trim(genre["name"]).lower() == key:
            if not genre["enabled"]:
                raise ToolError("validation_error", "同名题材已停用")
            exact.append(genre)
    # 同名启用项超过一个时无法确认该复用哪项。
    require(len(exact) <= 1)
    return exact[0] if exact else None


async def list_genres(args, ctx):
    """列出全部题材，包含已停用项。"""
    # read_genres 负责向网站读取题材，await 拿到的是已经检查过的列表。
    genres = await read_genres(ctx)
    # genres 是实际的题材列表。空的 next_actions 表示本次查询没有指定后续操作。
    data = {"genres": genres, "next_actions": []}
    # result 同时装入客户端可处理的字典和用户能直接阅读的文字。
    return result(data, f"已读取 {len(genres)} 个题材。")


async def create_genre(args, ctx):
    """创建前查重；并发冲突时只读回查一次。"""
    name = nonempty(args["name"])
    genres = await read_genres(ctx)
    existing = same_genre(genres, name)
    if existing:
        return result(dict(existing, reused=True, next_actions=[]), "已复用同名启用题材。")
    try:
        # 只有查重未命中时才发出创建请求，后台只需要题材名称。
        response = await ctx.client.json("POST", "/api/admin/genres", {"name": name})
        created = parse_genre(response)
        require(created["enabled"] and trim(created["name"]).lower() == name.lower())
        return result(dict(created, reused=False, next_actions=[]), "已创建题材。")
    except ToolError as error:
        if error.status != 409:
            raise
        # 无同名项时保留原冲突，不能把别人的写入算作本次成功。
        concurrent = same_genre(await read_genres(ctx), name)
        if not concurrent:
            raise
        return result(dict(concurrent, reused=True, next_actions=[]), "已复用并发创建的同名启用题材。")


async def list_missing_videos(args, ctx):
    """校验分页结构，再核对当前页的内容类型、页码和条目数。"""
    # 省略页码时让后台取第一页；urlencode 将参数字典变成查询字符串。
    params = {"content_type": args["content_type"]}
    if "page" in args:
        params["page"] = args["page"]
    query = urlencode(params)
    raw = await ctx.client.json("GET", "/api/admin/contents/missing-videos?" + query)
    data = validate_output("list_missing_videos", raw)
    page = data["page"]
    total = data["total"]
    require(data["content_type"] == args["content_type"] and page == args.get("page", 1))
    # 从总数中减去之前各页占用的条数，得到这一页应有多少条（最多一页）。
    size = data["size"]
    remaining = total - (page - 1) * size
    count = len(data["items"])
    require(count == max(0, min(size, remaining)))
    label = "电影" if args["content_type"] == "movie" else "单集"
    return result(data, f"缺视频的{label}共 {total} 条，第 {page} 页返回 {count} 条。")


async def get_system_overview(args, ctx):
    """验证整个快照和容量告警，媒体上传预检也可直接调用。"""
    raw = await ctx.client.json("GET", "/api/admin/system/overview")
    data = validate_output("get_system_overview", raw)
    # 契约保证只有一个媒体卷。该卷容量读不到时，告警列表应包含对应代码。
    volume = data["volumes"][0]
    unavailable = volume["status"] == "unavailable"
    has_warning = any(w["code"] == "storage_capacity_unavailable" for w in data["warnings"])
    require(unavailable == has_warning)
    return result(data, "已读取系统概览。")
