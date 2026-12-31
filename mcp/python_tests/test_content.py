"""通过可控后台响应验证内容工具的读写、身份检查与中断恢复。"""

import unittest
from types import SimpleNamespace

from movie_harbor.common import ToolError
from movie_harbor.content import HANDLERS
from movie_harbor.contracts import validate_input, validate_output


MOVIE = "aaaaaaaa-0000-0000-0000-000000000001"
SERIES = "bbbbbbbb-0000-0000-0000-000000000002"
SEASON = "cccccccc-0000-0000-0000-000000000003"
EPISODE = "dddddddd-0000-0000-0000-000000000004"


def movie(**changes):
    """构建合法电影，附上不应公开的海报路径。"""
    data = dict(id=MOVIE, name="Alien", synopsis="", year=1979, status="draft", version=2,
                is_private=False, poster={"id": EPISODE, "path": "hidden"}, video=None, duration_seconds=90)
    return {**data, **changes}


def episode(**changes):
    """构建一集已存在的剧集。"""
    return {**dict(id=EPISODE, number=1, name="Pilot", status="draft", version=1,
                   duration_seconds=120, video=None, season_id=SEASON), **changes}


def series(**changes):
    """构建只有一季一集的剧集。"""
    return movie(id=SERIES, **{"seasons": [dict(id=SEASON, number=1, episodes=[episode()])], **changes})


def overview():
    """构造一个完整的容量不可用快照，便于单独修改字段测试契约。"""
    counts = {kind: dict(draft=0, published=0, archived=0) for kind in ("movies", "series", "episodes")}
    counts.update(viewer_users=0, active_viewer_users=0, posters=dict(count=0, bytes=0), videos=dict(count=0, bytes=0))
    volume = dict(number=0, status="unavailable", total_bytes=None, available_bytes=None, writable_bytes=None,
                  reserve_bytes=100, asset_count=0, recorded_asset_bytes=0, accepts_uploads=False)
    warning = dict(code="storage_capacity_unavailable", scope="volume:0", message="无法读取媒体卷容量")
    return dict(sampled_at="2026-11-23T10:00:00.123456+00:00", application_version="1.2.3",
                status="attention", counts=counts, volumes=[volume], backup={"status": "unverifiable"}, warnings=[warning])


class Backend:
    """记录每次调用并依序取出回执，便于检查是否误发重复写入。"""

    def __init__(self, *responses):
        self.responses = iter(responses)
        self.calls = []

    async def json(self, method, path, body=None):
        self.calls.append((method, path, body))
        response = next(self.responses)
        if isinstance(response, Exception):
            raise response
        return response

    async def call(self, tool, **args):
        data = await HANDLERS[tool](args, SimpleNamespace(client=self))
        return data["structuredContent"]


class ContentTests(unittest.IsolatedAsyncioTestCase):
    async def test_catalog_keeps_candidates_and_filters_media(self):
        backend = Backend([movie(), movie(name=" Alien "), movie(name="Aliens")])
        out = await backend.call("search_movies", name=" ALIEN ")
        self.assertEqual(out["exact_match_count"], 2)
        self.assertTrue(out["requires_selection"])
        self.assertEqual([m["exact"] for m in out["matches"]], [True, True, False])
        self.assertEqual(out["matches"][0]["duration_minutes"], 2)
        self.assertNotIn("hidden", str(out))
        # 列表中未命中的条目也要校验。
        with self.assertRaises(ToolError):
            await Backend([movie(), movie(name="Other", version=True)]).call("search_movies", name="Alien")

    async def test_genre_race_and_disabled_name(self):
        row = dict(id=MOVIE, name="Drama", enabled=True)
        backend = Backend([], ToolError("version_conflict", status=409), [row])
        out = await backend.call("create_genre", name=" drama ", confirmed=True)
        self.assertTrue(out["reused"])
        self.assertEqual(backend.calls[1][-1], {"name": "drama"})
        with self.assertRaisesRegex(ToolError, "已停用"):
            await Backend([{**row, "enabled": False}]).call("create_genre", name="drama", confirmed=True)

    async def test_create_movie_and_optional_fields(self):
        args = dict(name=" Alien ", synopsis=" 简介 ", year=1979, duration_minutes=2,
                    genre_ids=[EPISODE], staged_poster_token=" token ", confirmed=True)
        backend = Backend(movie(duration_seconds=120), movie())
        out = await backend.call("create_movie", **args)
        self.assertEqual(out["next_actions"], ["upload_movie_video"])
        self.assertEqual(backend.calls[0][-1], dict(name="Alien", synopsis="简介", year=1979,
                         duration_seconds=120, genre_ids=[EPISODE], staged_poster_token="token", is_private=False))
        await backend.call("update_movie_metadata", movie_id=MOVIE, synopsis=" ", version=1)
        self.assertEqual(backend.calls[-1][-1], {"version": 1, "synopsis": " "})
        with self.assertRaises(ToolError):
            await Backend().call("create_movie", **{**args, "genre_ids": [EPISODE, EPISODE]})

    async def test_season_identity_and_absent_name(self):
        backend = Backend(series(), series())
        args = dict(series_id=SERIES.upper(), version=1, confirmed=True)
        out = await backend.call("create_season", **args, number=1)
        self.assertIsNone(out["name"])
        self.assertEqual(out["season_id"], SEASON)
        # 返回缺失 name 的旧回执可用于创建季，但不足以证明清空季名成功。
        with self.assertRaises(ToolError):
            await backend.call("set_season_name", **args, season_id=SEASON, name="  ")
        self.assertEqual(backend.calls[-1][-1], {"version": 1, "name": None})
        out = await Backend(series(status="archived")).call("get_series_structure", series_id=SERIES.upper())
        self.assertEqual(out["next_actions"], [])
        self.assertNotIn("season_id", out["seasons"][0]["episodes"][0])

    async def test_episode_rounding_and_wrong_parent(self):
        args = dict(series_id=SERIES, season_id=SEASON, version=1, duration_seconds=90)
        env = dict(series_version=3, episode=episode())
        backend = Backend(series(), env, {**env, "series_id": MOVIE})
        await backend.call("create_episode", **args, number=1, name="Pilot", confirmed=True)
        await backend.call("update_episode_metadata", **args, episode_id=EPISODE)
        self.assertEqual([call[-1]["duration_seconds"] for call in backend.calls], [120, 120])
        with self.assertRaises(ToolError):
            await backend.call("update_episode_metadata", **args, episode_id=EPISODE)

    async def test_synopsis_reconcile_after_response_loss(self):
        backend = Backend(movie(status="published"), ToolError("timeout"), movie(status="archived", version=3),
                          movie(version=4), movie(version=5, synopsis="新版"))
        out = await backend.call("update_content_synopsis", content_type="movie", content_id=MOVIE,
                                 version=2, synopsis=" 新版 ")
        self.assertEqual(out["version"], 5)
        self.assertEqual([call[0] for call in backend.calls], ["GET", "POST", "GET", "POST", "PATCH"])
        self.assertEqual([call[-1]["version"] for call in backend.calls if call[-1]], [2, 3, 4])

    async def test_synopsis_does_not_continue_from_unconfirmed_write(self):
        backend = Backend(movie(status="published"), ToolError("network_error"), movie(version=9))
        with self.assertRaisesRegex(ToolError, "版本为 9"):
            await backend.call("update_content_synopsis", content_type="movie", content_id=MOVIE, version=2, synopsis="")
        self.assertEqual(len(backend.calls), 3)

    async def test_missing_video_pagination_and_inconsistent_overview(self):
        page = dict(content_type="series", page=2, size=20, total=20, items=[])
        snapshot = overview()
        backend = Backend(page, {**page, "total": 21}, snapshot, {**snapshot, "warnings": []},
                          {**snapshot, "internal_path": "hidden"})
        self.assertEqual(await backend.call("list_missing_videos", content_type="series", page=2), page)
        self.assertTrue(backend.calls[0][1].endswith("content_type=series&page=2"))
        with self.assertRaises(ToolError):
            await backend.call("list_missing_videos", content_type="series", page=2)
        self.assertEqual(await backend.call("get_system_overview"), snapshot)
        for _ in range(2):
            with self.assertRaises(ToolError):
                await backend.call("get_system_overview")

    async def test_supplied_screen_info_is_forwarded_and_checked(self):
        """创建和更新都能传可选资料，服务端漏存时不能报告成功。"""
        supplied = {"douban_rating": 8.9, "directors": ["甲导演"],
                    "cast": [{"name": "丙演员", "character": "主角"}]}
        backend = Backend(movie(duration_seconds=120, screen_info=supplied),
                          series(screen_info={"douban_rating": 9.0}))
        args = dict(name="Alien", synopsis="简介", year=1979, genre_ids=[EPISODE],
                    staged_poster_token="token", confirmed=True)
        create_args = validate_input("create_movie", {**args, "duration_minutes": 2, "screen_info": supplied})
        await backend.call("create_movie", **create_args)
        self.assertEqual(backend.calls[0][-1]["screen_info"], supplied)
        await backend.call("update_series_metadata", series_id=SERIES, version=1,
                           screen_info={"douban_rating": 9.0})
        self.assertEqual(backend.calls[1][-1]["screen_info"], {"douban_rating": 9.0})
        with self.assertRaises(ToolError):
            await Backend(series()).call("create_series", **args, screen_info=supplied)
        lookup = await Backend([movie(screen_info={**supplied, "internal": "excluded"})]).call(
            "search_movies", name="Alien")
        validate_output("search_movies", lookup)
        self.assertEqual(lookup["matches"][0]["screen_info"], supplied)
