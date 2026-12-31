"""检查管理 API 的内容回执，只保留 MCP 允许公开的字段。"""

import re

from .common import ToolError


def require(condition):
    """后端数据不符合约定时返回统一错误，避免暴露媒体路径。"""
    if not condition:
        raise ToolError("invalid_response")


def obj(value):
    """取字段前确认收到的是 JSON 对象。"""
    require(isinstance(value, dict))
    return value


def array(value):
    """遍历前确认收到的是 JSON 数组。"""
    require(isinstance(value, list))
    return value


def identifier(value):
    """校验 UUID 的字符和分段，并兼容历史数据的零版本位。"""
    require(isinstance(value, str) and re.fullmatch(
        r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", value))
    return value


def number(value, maximum=2**53-1):
    """版本、时长和序号必须为正整数；布尔值不能作为数字。"""
    require(type(value) is int and 1 <= value <= maximum)
    return value


def string(value):
    """名称和简介允许为空，但后端必须提供字符串。"""
    require(isinstance(value, str))
    return value


def boolean(value):
    """只接受 JSON 的 true 和 false。"""
    require(type(value) is bool)
    return value


def status(value):
    """校验服务端支持的三种生命周期状态。"""
    require(value in ("draft", "published", "archived"))
    return value


def nullable(data, key, parser):
    """字段必须存在；显式 null 表示尚未设置。"""
    require(key in data)
    if data[key] is None:
        return None
    # parser 是调用者传入的函数，例如解析 poster 时这里会调用 media。
    return parser(data[key])


def duration(value):
    """时长以正整数秒存储，不能超过后端的 32 位整数范围。"""
    return number(value, 2_147_483_647)


def year(value):
    """年份可从公元 1 年到 9999 年。"""
    return number(value, 9999)


def media(value):
    """媒体对象只公开标识，舍弃路径等附加字段。"""
    return {"id": identifier(obj(value).get("id"))}


def parse_episode(value):
    """检查单集的基本信息和视频引用。"""
    data = obj(value)
    return {
        "id": identifier(data.get("id")), "number": number(data.get("number")),
        "name": string(data.get("name")), "status": status(data.get("status")),
        "version": number(data.get("version")), "video": nullable(data, "video", media),
        "duration_seconds": nullable(data, "duration_seconds", duration),
    }


def parse_seasons(value):
    """逐季校验其单集，兼容旧回执省略季名。"""
    seasons = []
    for item in array(value):
        data = obj(item)
        # 先逐一检查这个季里的单集，再把整季加入结果。
        episodes = []
        for item_episode in array(data.get("episodes")):
            episodes.append(parse_episode(item_episode))
        season = {
            "id": identifier(data.get("id")),
            "number": number(data.get("number")),
            "episodes": episodes,
        }
        if "name" in data:
            season["name"] = nullable(data, "name", string)
        seasons.append(season)
    return seasons


def parse_screen_info(value):
    """只返回展示资料允许公开的字段，其他后端扩展不进入 MCP 回执。"""
    if value is None:
        return None
    data = obj(value)
    parsed = {}
    for key in ("douban_url", "credits_source_url"):
        if key in data:
            parsed[key] = nullable(data, key, string)
    if "douban_rating" in data:
        rating = data["douban_rating"]
        require(rating is None or (type(rating) in (float, int) and 0 <= rating <= 10))
        parsed["douban_rating"] = rating
    for key in ("directors", "writers"):
        if key in data:
            parsed[key] = [string(name) for name in array(data[key])]
    if "cast" in data:
        parsed["cast"] = []
        for value in array(data["cast"]):
            member = obj(value)
            actor = {"name": string(member.get("name"))}
            if "character" in member:
                actor["character"] = nullable(member, "character", string)
            parsed["cast"].append(actor)
    return parsed


def parse_content(kind, value, with_synopsis=False):
    """按电影或整剧的结构校验管理 API 返回的内容。"""
    data = obj(value)
    parsed = {
        "id": identifier(data.get("id")), "name": string(data.get("name")),
        "year": nullable(data, "year", year),
        "status": status(data.get("status")), "version": number(data.get("version")),
        "is_private": boolean(data.get("is_private")), "poster": nullable(data, "poster", media),
    }
    # 旧服务可省略展示资料，但主动写入时必须从回执读回该字段。
    if "screen_info" in data:
        parsed["screen_info"] = parse_screen_info(data["screen_info"])
    # 简介编辑必须能读回简介，其他工具只读取所需字段。
    if with_synopsis:
        parsed["synopsis"] = string(data.get("synopsis"))
    if kind == "movie":
        parsed["video"] = nullable(data, "video", media)
        parsed["duration_seconds"] = nullable(data, "duration_seconds", duration)
    else:
        parsed["seasons"] = parse_seasons(data.get("seasons"))
    return parsed


def parse_episode_envelope(value, series_id, season_id, episode_id):
    """核对单集及所属季，并分别核对新接口可能返回的两个父剧标识。"""
    data = obj(value)
    raw = obj(data.get("episode"))
    episode = parse_episode(raw)
    episode["season_id"] = identifier(raw.get("season_id"))
    require(episode["id"] == episode_id and episode["season_id"] == season_id)
    parsed = {"episode": episode, "series_version": number(data.get("series_version"))}
    # 后端可能把父剧 ID 放在 episode 内、放在外层，或两处都有，存在的都要检查。
    for source, target in ((raw, episode), (data, parsed)):
        if "series_id" in source:
            target["series_id"] = identifier(source["series_id"])
            require(target["series_id"] == series_id)
    return parsed


def parse_genre(value):
    """题材只保留标识、名称和启用状态。"""
    data = obj(value)
    return {
        "id": identifier(data.get("id")), "name": string(data.get("name")),
        "enabled": boolean(data.get("enabled")),
    }
