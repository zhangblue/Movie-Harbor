"""验证永久删除的预览、确认、版本传递和中途失败。"""

import unittest

from movie_harbor.common import ToolError
from movie_harbor.contracts import validate_input, validate_output
from movie_harbor.deletion import delete_content
from python_tests.test_lifecycle import MOVIE, EP, SERIES, SEASON, context, episode, parent, snap


MOVIE_TARGET = dict(content_type="movie", content_id=MOVIE)
SEASON_TARGET = dict(content_type="season", content_id=SEASON, series_id=SERIES)
EP_TARGET = dict(content_type="episode", content_id=EP, season_id=SEASON, series_id=SERIES)
CONFIRM = dict(confirmed=True, confirmation_name="样片", version=1)
IMPACT = dict(name="样片", version=1, season_count=0, episode_count=0, media_count=1)
SEASON_IMPACT = dict(display_name="样片", version=1, season_count=1, episode_count=2, media_count=2)
SECOND = "eeeeeeee-0000-0000-0000-000000000005"


def two_published():
    """创建两集已发布的目标季及另一季，检查转换范围。"""
    series = parent(1)
    first = episode("published", 3, 1)["episode"]
    series["seasons"][0].update(name="样片", episodes=[first, {**first, "id": SECOND}])
    series["seasons"].append(dict(id=MOVIE, number=2, episodes=[{**first, "id": SERIES}]))
    return series


class DeletionTests(unittest.IsolatedAsyncioTestCase):
    """使用预排的后端响应验证写入只发生在确认之后。"""

    async def test_preview_and_guard(self):
        """预览只读，错误名称、过期版本或残缺确认均不允许下线。"""
        for extra in ({}, {**CONFIRM, "version": 2}, {**CONFIRM, "confirmation_name": "样片 "}):
            ctx = context(IMPACT, dict(snap("published", 1), name="样片"))
            args = validate_input("delete_content", {**MOVIE_TARGET, **extra})
            if extra:
                with self.assertRaises(ToolError):
                    await delete_content(args, ctx)
            else:
                data = (await delete_content(args, ctx))["structuredContent"]
                validate_output("delete_content", data)
                self.assertEqual((data["deleted"], data["name"], data["draft_count"]), (False, "样片", 1))
            self.assertTrue(all(method == "GET" for method, *_ in ctx.client.calls))
        for args in ({**MOVIE_TARGET, "confirmed": True}, {**MOVIE_TARGET, "series_id": SERIES},
                     {**EP_TARGET, "season_id": "../x"}, dict(content_type="season", content_id=SEASON),
                     {**MOVIE_TARGET, **CONFIRM, "version": True}):
            with self.assertRaises(ToolError):
                validate_input("delete_content", args)

    async def test_inconsistent_preview_never_writes(self):
        """名称、归属、版本或影响数有矛盾时，不能进入归档或删除。"""
        for target, impact, detail in [
            (MOVIE_TARGET, IMPACT, dict(snap("draft", 1), name="其他电影")),
            (MOVIE_TARGET, IMPACT, dict(snap("published", 2), name="样片")),
            (MOVIE_TARGET, dict(IMPACT, episode_count=1), dict(snap("draft", 1), name="样片")),
            (SEASON_TARGET, SEASON_IMPACT, dict(two_published(), id=MOVIE)),
            (SEASON_TARGET, dict(SEASON_IMPACT, episode_count=1), two_published()),
            (SEASON_TARGET, dict(SEASON_IMPACT, display_name="其他季"), two_published()),
        ]:
            ctx = context(impact, detail)
            with self.subTest(target=target, impact=impact), self.assertRaises(ToolError):
                await delete_content({**target, **CONFIRM, "confirmation_name": impact.get("display_name", "样片")}, ctx)
            self.assertTrue(all(method == "GET" for method, *_ in ctx.client.calls))

    async def test_top_level(self):
        """电影和整剧已发布时先归档再转草稿，归档或草稿直接删除。"""
        for kind, key, collection in (("movie", MOVIE, "movies"), ("series", SERIES, "series")):
            for status in ("published", "archived", "draft"):
                steps = [snap("archived", 2, key), snap("draft", 3, key)] if status == "published" else []
                detail = dict(snap(status, 1, key), name="样片", seasons=[])
                ctx = context(IMPACT, detail, *steps, dict(deleted_media_count=1))
                args = dict(content_type=kind, content_id=key, **CONFIRM)
                data = (await delete_content(args, ctx))["structuredContent"]
                validate_output("delete_content", data)
                self.assertTrue(data["deleted"])
                path = f"/api/admin/{collection}/{key}"
                writes = [("POST", path + "/archive", {"version": 1}),
                          ("POST", path + "/draft", {"version": 2})] if steps else []
                self.assertEqual(ctx.client.calls, [("GET", path + "/delete-impact", None), ("GET", path, None),
                                                    *writes, ("DELETE", path, {"version": 1 + len(steps)})])

    async def test_episode(self):
        """单集转换带父版本，最终删除使用单集自己的版本。"""
        impact = dict(display_name="单集", version=1, season_count=0, episode_count=1, media_count=1)
        ctx = context(impact, episode("published", 1, 7), episode("archived", 2, 8),
                      episode("draft", 3, 9), dict(deleted_media_count=1))
        await delete_content({**EP_TARGET, **CONFIRM, "confirmation_name": "单集"}, ctx)
        path = f"/api/admin/series/{SERIES}/seasons/{SEASON}/episodes/{EP}"
        self.assertEqual(ctx.client.calls[2:], [
            ("POST", path + "/archive", dict(version=1, series_version=7)),
            ("POST", path + "/draft", dict(version=2, series_version=8)),
            ("DELETE", path, dict(version=3))])

    async def test_whole_series_cascades_once(self):
        """整剧由后端级联，避免删整剧时逐个写子项。"""
        series = dict(two_published(), name="样片", status="published")
        impact = dict(IMPACT, season_count=2, episode_count=3, media_count=4)
        ctx = context(impact, series, snap("archived", 2, SERIES), snap("draft", 3, SERIES),
                      dict(deleted_media_count=4))
        target = dict(content_type="series", content_id=SERIES, **CONFIRM)
        data = (await delete_content(target, ctx))["structuredContent"]
        self.assertEqual((data["draft_count"], data["deleted_media_count"]), (1, 4))
        self.assertFalse(any("/seasons/" in path for _, path, _ in ctx.client.calls))

    async def test_default_season_name_and_mixed_states(self):
        """未命名季按显示名确认，草稿、已归档和其他季的单集保持原状态。"""
        series = two_published()
        first = series["seasons"][0]
        del first["name"]
        first["episodes"][1]["status"] = "archived"
        first["episodes"].append(dict(first["episodes"][0], id=SEASON, status="draft"))
        impact = dict(SEASON_IMPACT, display_name="第 1 季", episode_count=3)
        ctx = context(impact, series, episode("archived", 4, 2), episode("draft", 5, 3), dict(deleted_media_count=2))
        data = (await delete_content(dict(**SEASON_TARGET, version=1, confirmation_name="第 1 季", confirmed=True),
                                     ctx))["structuredContent"]
        self.assertEqual(data["draft_count"], 1)
        self.assertEqual([call[0] for call in ctx.client.calls], ["GET", "GET", "POST", "POST", "DELETE"])
        self.assertEqual(ctx.client.calls[-1][2], {"version": 3})

    async def test_season(self):
        """跨单集传递父剧版本，遇到冲突保留进度并停止。"""
        for fail in (True, False):
            second = episode("archived", 4, 4)
            second["episode"]["id"] = SECOND
            last = episode("draft", 5, 5)
            last["episode"]["id"] = SECOND
            ctx = context(SEASON_IMPACT, two_published(), episode("archived", 4, 2), episode("draft", 5, 3),
                          second, ToolError("version_conflict", status=409) if fail else last,
                          dict(deleted_media_count=2))
            args = {**SEASON_TARGET, **CONFIRM}
            if fail:
                with self.assertRaises(ToolError) as error:
                    await delete_content(args, ctx)
                self.assertEqual(error.exception.details["drafted_ids"], [EP])
                self.assertEqual(error.exception.details["last_confirmed_status"], "archived")
                self.assertFalse(any(method == "DELETE" for method, *_ in ctx.client.calls))
            else:
                data = (await delete_content(args, ctx))["structuredContent"]
                validate_output("delete_content", data)
                self.assertEqual(ctx.client.calls[-1], ("DELETE", f"/api/admin/series/{SERIES}/seasons/{SEASON}",
                                                       {"version": 5}))
            self.assertEqual([body["series_version"] for method, _, body in ctx.client.calls if method == "POST"],
                             [1, 2, 3, 4])

    async def test_deletion_failure(self):
        """区分数据库提交后收尾失败、网络中断和明确拒绝，任何情况下只尝试一次。"""
        for failure, outcome in [(ToolError("media_delete_finalization_failed", status=500), "committed"),
                                 (ToolError("timeout"), "unknown"), ({"deleted_media_count": False}, "unknown"),
                                 (ToolError("version_conflict", status=409), "not_committed")]:
            ctx = context(IMPACT, dict(snap("draft", 1), name="样片"), failure)
            with self.assertRaises(ToolError) as error:
                await delete_content({**MOVIE_TARGET, **CONFIRM}, ctx)
            self.assertEqual(error.exception.details["commit_status"], outcome)
            self.assertEqual([call[0] for call in ctx.client.calls], ["GET", "GET", "DELETE"])
