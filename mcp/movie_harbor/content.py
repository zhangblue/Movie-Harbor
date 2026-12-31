"""内容工具入口，负责把已校验的 MCP 参数转换为后端的管理请求。"""

from .common import ToolError, result
from .content_api import parse_content, parse_episode_envelope, require
from .content_catalog import (
    create_genre, get_series_structure, get_system_overview, list_genres, list_missing_videos,
    minutes, nonempty, search_movies, search_series, trim,
)


def receipt(item, actions, summary, **extra):
    """将版本和状态与下一步操作一起返回，供调用者继续操作。"""
    fields = {"id": item["id"], "version": item["version"], "status": item["status"]}
    fields["next_actions"] = actions
    # **extra 收集调用方额外传入的命名参数，例如单集变更后的 series_version。
    fields.update(extra)
    return result(fields, summary)


def metadata(args, fields, creating=False):
    """按允许名单构造正文，只发送用户实际提供的元数据。"""
    body = {}
    for field in fields:
        if field in args:
            body[field] = args[field]
    for key in ("name", "staged_poster_token"):
        if key in body:
            body[key] = nonempty(body[key])
    if creating:
        body["synopsis"] = nonempty(body["synopsis"])
    # 检查题材重复以及空更新等跨字段约束。
    # set 会去掉重复值，因此集合变短表示用户重复提交了同一个题材。
    genres = body.get("genre_ids", [])
    if len(genres) != len(set(genres)):
        raise ToolError("validation_error", "题材 ID 不可重复")
    if not creating and not body:
        raise ToolError("validation_error", "至少提供一个修改字段")
    if "duration_minutes" in body:
        body["duration_seconds"] = body.pop("duration_minutes") * 60
    return body


MAX_CREDITS_PER_ROLE = 20


META_FIELDS = ("name", "year", "synopsis", "genre_ids", "screen_info")


def confirm_screen_info(item, body):
    """对已提交的展示字段逐项核对；服务端省略该字段时不报告写入成功。"""
    if "screen_info" not in body:
        return
    require("screen_info" in item)
    requested = body["screen_info"]
    saved = item["screen_info"]
    if requested is None:
        require(saved is None)
        return
    saved = saved or {}
    for key, value in requested.items():
        if key in ("douban_url", "credits_source_url"):
            require(saved.get(key) == ((value or "").strip() or None))
        elif key == "credit_photos":
            people = set(saved.get("directors", []) + saved.get("writers", []))
            people.update(member["name"] for member in saved.get("cast", []))
            expected = {name.strip(): url.strip() for name, url in (value or {}).items()
                        if name.strip() in people and url.strip()}
            require(saved.get(key, {}) == expected)
        elif key in ("directors", "writers"):
            require(saved.get(key, []) == [name.strip() for name in (value or [])[:MAX_CREDITS_PER_ROLE]])
        elif key == "cast":
            expected = [(member["name"].strip(), (member.get("character") or "").strip() or None)
                        for member in (value or [])[:MAX_CREDITS_PER_ROLE]]
            actual = [(member["name"], member.get("character")) for member in saved.get(key, [])]
            require(actual == expected)
        else:
            require(saved.get(key) == value)


async def create_top_level(kind, args, ctx):
    """创建整部电影或整剧，并核对服务端保存的访问范围。"""
    movie = kind == "movie"
    fields = META_FIELDS + ("staged_poster_token",)
    if movie:
        fields += ("duration_minutes",)
    body = metadata(args, fields, creating=True)
    # MCP 用 public/private 表示访问范围，网站接口接收布尔值 is_private。
    body["is_private"] = args.get("visibility", "public") == "private"
    path = "/api/admin/movies" if movie else "/api/admin/series"
    response = await ctx.client.json("POST", path, body)
    item = parse_content(kind, response)
    # 校验网站保存的访问范围和电影时长，再返回新草稿的标识。
    require(item["is_private"] == body["is_private"])
    confirm_screen_info(item, body)
    if movie:
        require(item["duration_seconds"] == body["duration_seconds"])
    label = "电影" if movie else "剧集"
    scope = "私密" if body["is_private"] else "公开"
    actions = ["upload_movie_video"] if movie else ["create_season"]
    return receipt(item, actions, f"已创建完整{scope}{label}草稿。")


async def create_movie(args, ctx):
    """创建完整电影草稿。"""
    return await create_top_level("movie", args, ctx)


async def create_series(args, ctx):
    """创建完整剧集草稿。"""
    return await create_top_level("series", args, ctx)


def video_actions(item, kind):
    """有视频时提示替换或转换状态；没有视频时提示首次上传。"""
    if item["video"] is not None:
        return [f"replace_{kind}_video", "transition_content_lifecycle"]
    return [f"upload_{kind}_video"]


async def update_movie_metadata(args, ctx):
    """按电影版本只修改提供的字段。"""
    movie_id = args["movie_id"]
    body = metadata(args, META_FIELDS + ("duration_minutes",))
    body["version"] = args["version"]
    response = await ctx.client.json("PATCH", "/api/admin/movies/" + movie_id, body)
    movie = parse_content("movie", response)
    require(movie["id"] == movie_id)
    confirm_screen_info(movie, body)
    if "duration_seconds" in body:
        require(movie["duration_seconds"] == body["duration_seconds"])
    return receipt(movie, video_actions(movie, "movie"), "已更新电影元数据。")


async def update_series_metadata(args, ctx):
    """按整剧版本修改元数据。"""
    series_id = args["series_id"]
    body = metadata(args, META_FIELDS)
    body["version"] = args["version"]
    response = await ctx.client.json("PATCH", "/api/admin/series/" + series_id, body)
    series = parse_content("series", response)
    require(series["id"] == series_id)
    confirm_screen_info(series, body)
    return receipt(series, ["get_series_structure"], "已更新剧集元数据。")


def exactly_one(items, key, value):
    """按标识或序号唯一定位目标，避免错误选中另一个季或单集。"""
    matches = [item for item in items if item[key] == value]
    require(len(matches) == 1)
    return matches[0]


def season_name(value):
    """季名称按 Unicode 空白字符裁剪，空名称恢复默认显示。"""
    # Python 默认 strip 会多删除四个控制字符，这里显式列出 Unicode White_Space。
    spaces = "\t\n\v\f\r \x85\xa0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"
    if value is None:
        return None
    return value.strip(spaces) or None


async def create_season(args, ctx):
    """创建季，并从返回的整个剧集中确认新季。"""
    series_id = args["series_id"].lower()
    body = {"version": args["version"], "number": args["number"]}
    if "name" in args:
        body["name"] = season_name(args["name"])
    path = f"/api/admin/series/{series_id}/seasons"
    response = await ctx.client.json("POST", path, body)
    series = parse_content("series", response)
    require(series["id"] == series_id)
    # 创建时还没有新季的 ID，回执中的季序号是本次可用的查找条件。
    selected = exactly_one(series["seasons"], "number", args["number"])
    require(selected.get("name") == body.get("name"))
    return result(dict(series_id=series_id, series_version=series["version"], season_id=selected["id"],
                       name=selected.get("name"), next_actions=["create_episode"]), "已创建季，请使用最新剧集版本继续操作。")


async def set_season_name(args, ctx):
    """保存或清空季名，允许后端对重复设置保持原版本。"""
    series_id, season_id = args["series_id"].lower(), args["season_id"].lower()
    version, name = args["version"], season_name(args["name"])
    path = f"/api/admin/series/{series_id}/seasons/{season_id}/name"
    raw = await ctx.client.json("PATCH", path, {"version": version, "name": name})
    series = parse_content("series", raw)
    require(series["id"] == series_id and series["version"] in (version, version + 1))
    selected = exactly_one(series["seasons"], "id", season_id)
    require("name" in selected and selected["name"] == name)
    return result(dict(series_id=series_id, season_id=season_id, series_version=series["version"],
                       name=name, next_actions=["get_series_structure"]),
                  "已恢复默认季名称。" if name is None else "已保存自定义季名称。")


def episode_seconds(seconds):
    """把秒数四舍五入到分钟，且保证后端整数可存储。"""
    rounded = minutes(seconds) * 60
    if rounded > 2_147_483_647:
        raise ToolError("validation_error", "电影时长超出 Movie Harbor 支持范围")
    return rounded


async def create_episode(args, ctx):
    """在指定季下创建单集，从父剧回执中定位新单集。"""
    series_id, season_id = args["series_id"], args["season_id"]
    body = dict(version=args["version"], number=args["number"], name=nonempty(args["name"]),
                duration_seconds=episode_seconds(args["duration_seconds"]))
    path = f"/api/admin/series/{series_id}/seasons/{season_id}/episodes"
    response = await ctx.client.json("POST", path, body)
    series = parse_content("series", response)
    require(series["id"] == series_id)
    # 先定位季，再在该季内按序号定位新集，其他季也可能有相同集序号。
    selected = exactly_one(series["seasons"], "id", season_id)
    episode = exactly_one(selected["episodes"], "number", body["number"])
    return receipt(episode, ["upload_episode_video"], "已创建具名、含时长的单集草稿。", series_version=series["version"])


async def update_episode_metadata(args, ctx):
    """单集更新使用自己的版本，响应同时携带父剧版本。"""
    series_id, season_id, episode_id = args["series_id"], args["season_id"], args["episode_id"]
    body = metadata(args, ("number", "name", "duration_seconds"))
    body["version"] = args["version"]
    if "duration_seconds" in body:
        body["duration_seconds"] = episode_seconds(body["duration_seconds"])
    path = f"/api/admin/series/{series_id}/seasons/{season_id}/episodes/{episode_id}"
    raw = await ctx.client.json("PATCH", path, body)
    parsed = parse_episode_envelope(raw, series_id, season_id, episode_id)
    episode = parsed["episode"]
    return receipt(episode, video_actions(episode, "episode"), "已更新单集元数据。", series_version=parsed["series_version"])


async def update_content_synopsis(args, ctx):
    """按用户提供的版本转回草稿，并在写入结果不明时从后台核对进度。"""
    kind, content_id = args["content_type"], args["content_id"]
    base = "/api/admin/movies/" if kind == "movie" else "/api/admin/series/"
    path = base + content_id

    async def read():
        """读取同一对象的状态、版本与简介。"""
        response = await ctx.client.json("GET", path)
        item = parse_content(kind, response, with_synopsis=True)
        require(item["id"] == content_id)
        return item

    async def write(method, endpoint, body, target):
        """每次写入只接受精确递增的版本；不确定时读回，不重发写请求。"""
        def matches(item):
            """检查目标、状态、版本，以及本次写入的简介。"""
            expected_version = body["version"] + 1
            synopsis_matches = "synopsis" not in body or item["synopsis"] == body["synopsis"]
            return (item["id"] == content_id and item["status"] == target
                    and item["version"] == expected_version and synopsis_matches)
        try:
            raw = await ctx.client.json(method, endpoint, body)
            item = parse_content(kind, raw, with_synopsis=True)
            require(matches(item))
            return item
        except ToolError as error:
            if error.code not in ("network_error", "timeout", "invalid_response", "response_too_large"):
                raise
        # 请求可能已经生效。重新读取只会查看状态，不会再次改变版本。
        try:
            latest = await read()
        except Exception as error:
            # 写请求的结果仍不确定。即使回查遇到意外异常，也要保留最后可信版本。
            raise ToolError("invalid_response", f"简介修改未完成，且无法确认当前状态；最后确认版本为 {body['version']}，请重新读取内容后重试。") from error
        if matches(latest):
            return latest
        raise ToolError("version_conflict", f"简介修改未完成；内容当前状态为 {latest['status']}，版本为 {latest['version']}，请使用该版本重新调用。")

    current = await read()
    if current["version"] != args["version"]:
        raise ToolError("version_conflict")
    # 已发布内容需先下线，再使用最新版本转草稿。每一步只在前一步已确认后执行。
    if current["status"] == "published":
        current = await write("POST", path + "/archive", {"version": current["version"]}, "archived")
    if current["status"] == "archived":
        current = await write("POST", path + "/draft", {"version": current["version"]}, "draft")
    updated = await write("PATCH", path, {"version": current["version"], "synopsis": trim(args["synopsis"])}, "draft")
    actions = ["get_series_structure"]
    if kind == "movie":
        actions = ["transition_content_lifecycle"] if updated["video"] else ["upload_movie_video"]
    return receipt(updated, actions, "已修改简介，内容保持草稿状态。")


# 工具名与处理函数同名，统一注册入口可以直接按协议名称查找。
HANDLERS = {func.__name__: func for func in (
    create_genre, get_series_structure, get_system_overview, list_genres, list_missing_videos,
    search_movies, search_series, create_movie, create_series, create_season, set_season_name,
    create_episode, update_movie_metadata, update_series_metadata, update_episode_metadata,
    update_content_synopsis,
)}
