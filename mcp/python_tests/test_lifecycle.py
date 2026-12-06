"""通过预排读写回执，验证状态转换的身份、版本、顺序与失败恢复。"""

import unittest
from types import SimpleNamespace

from movie_harbor.common import ToolError
from movie_harbor.lifecycle import batch_publish, set_visibility, transition


MOVIE = "aaaaaaaa-0000-0000-0000-000000000001"
SERIES = "bbbbbbbb-0000-0000-0000-000000000002"
SEASON = "cccccccc-0000-0000-0000-000000000003"
EP = "dddddddd-0000-0000-0000-000000000004"


class Client:
    """按顺序返回给定快照，同时记录请求是否重试、错序或使用旧版本。"""

    def __init__(self, *responses):
        self.responses = list(responses)
        self.calls = []

    async def json(self, method, path, body=None):
        self.calls.append((method, path, body))
        response = self.responses.pop(0)
        if isinstance(response, Exception):
            raise response
        return response


def context(*responses):
    """为每个用例独立创建上下文。"""
    return SimpleNamespace(client=Client(*responses))


def movie(status, version=1):
    """构造单项电影转换参数。"""
    return dict(content_type="movie", content_id=MOVIE, version=version, target_status=status, confirmed=True)


def snap(status, version, content=MOVIE):
    """只给顶层维护工具提供最少响应字段。"""
    return dict(id=content, status=status, version=version)


def episode(status, version, parent_version):
    """构造单集详情，并提供写入后同时改变的父版本。"""
    return {"episode": {**snap(status, version, EP), "name": "单集", "video": None,
                        "duration_seconds": None, "number": 1, "season_id": SEASON}, "series_version": parent_version}


def parent(version):
    """构造完整的剧季集层级。"""
    return {**snap("draft", version, SERIES),
            "seasons": [{"id": SEASON, "number": 1, "episodes": [episode("draft", 1, version)["episode"]]}]}


class LifecycleTests(unittest.IsolatedAsyncioTestCase):
    """验证公开 MCP 工具及供字幕工具调用的状态转换入口。"""

    async def test_privacy_noop_normalizes_and_validates_version(self):
        args = dict(content_type="movie", content_id=MOVIE.upper(), visibility="private", confirmed=True, version=1)
        for version in (1, 2):
            ctx = context(dict(id=MOVIE, version=version, is_private=True))
            if version == 1:
                self.assertEqual((await set_visibility(args, ctx))["structuredContent"]["content_id"], MOVIE)
            else:
                with self.assertRaises(ToolError) as caught:
                    await set_visibility(args, ctx)
                self.assertEqual(caught.exception.code, "version_conflict")
            self.assertEqual(ctx.client.calls, [("GET", "/api/admin/movies/" + MOVIE, None)])

    async def test_privacy_bad_receipt_reads_once_and_excludes_stale_snapshot(self):
        args = dict(content_type="series", content_id=SERIES, visibility="public", confirmed=True, version=3)
        before = dict(id=SERIES, version=3, is_private=True)
        ctx = context(before, {**before, "version": 4}, {**before, "is_private": False})
        with self.assertRaises(ToolError) as caught:
            await set_visibility(args, ctx)
        self.assertEqual(caught.exception.code, "invalid_response")
        self.assertIsNone(caught.exception.details["current_visibility"])
        self.assertEqual(caught.exception.details["last_confirmed_visibility"], "private")
        self.assertEqual([call[0] for call in ctx.client.calls], ["GET", "PUT", "GET"])

    async def test_lost_publish_receipt_observes_new_state_without_repeating_write(self):
        ctx = context(snap("draft", 1), ToolError("timeout"), snap("published", 2))
        with self.assertRaises(ToolError) as caught:
            await transition(movie("published"), ctx)
        self.assertEqual(caught.exception.code, "write_result_unknown")
        self.assertEqual(caught.exception.details["current_status"], "published")
        self.assertEqual(caught.exception.details["commit_status"], "unknown")
        self.assertEqual(len(ctx.client.calls), 3)

    async def test_partial_transition_records_rejected_second_step(self):
        ctx = context(snap("published", 1), snap("archived", 2), ToolError("version_conflict", status=409))
        with self.assertRaises(ToolError) as caught:
            await transition(movie("draft"), ctx)
        self.assertEqual(caught.exception.code, "partial_transition")
        self.assertEqual(caught.exception.details["last_confirmed_status"], "archived")
        self.assertEqual(caught.exception.details["commit_status"], "not_committed")
        self.assertEqual(caught.exception.details["cause_code"], "version_conflict")
        self.assertEqual(ctx.client.calls[-1][2], {"version": 2})

    async def test_draft_cannot_archive_and_same_state_is_idempotent(self):
        ctx = context(snap("draft", 1), snap("draft", 1))
        with self.assertRaises(ToolError) as caught:
            await transition(movie("archived"), ctx)
        self.assertEqual(caught.exception.code, "invalid_transition")
        output = (await transition(movie("draft"), ctx))["structuredContent"]
        self.assertEqual(output["transitioned_through"], [])
        self.assertEqual([x[0] for x in ctx.client.calls], ["GET", "GET"])

    async def test_batch_advances_parent_version_and_reports_original_order(self):
        args = {"confirmed": True, "items": [
            dict(content_type="series", content_id=SERIES, version=3),
            dict(content_type="episode", content_id=EP, series_id=SERIES, season_id=SEASON, version=1, series_version=3),
        ]}
        ctx = context(parent(3), episode("draft", 1, 3), episode("published", 2, 4),
                      snap("draft", 4, SERIES), snap("published", 5, SERIES))
        rows = (await batch_publish(args, ctx))["structuredContent"]["items"]
        self.assertEqual([r["content_type"] for r in rows], ["series", "episode"])
        self.assertEqual([r["outcome"] for r in rows], ["published", "published"])
        self.assertEqual(ctx.client.calls[2][2], {"version": 1, "series_version": 3})
        self.assertEqual(ctx.client.calls[-1][2], {"version": 4})

    async def test_batch_stops_stale_parent_and_rejects_duplicated_targets(self):
        item = dict(content_type="episode", content_id=EP, series_id=SERIES, season_id=SEASON, version=1, series_version=2)
        ctx = context(parent(3))
        rows = (await batch_publish({"confirmed": True, "items": [item]}, ctx))["structuredContent"]["items"]
        self.assertEqual(rows[0]["code"], "version_conflict")
        for other in ({**item, "content_id": EP.upper()}, dict(content_type="series", content_id=SERIES, version=99)):
            with self.assertRaises(ToolError):
                await batch_publish({"confirmed": True, "items": [item, other]}, ctx)
        self.assertEqual(len(ctx.client.calls), 1)

    async def test_wrong_episode_parent_never_writes(self):
        item = dict(content_type="episode", content_id=EP, series_id=SERIES, season_id=SEASON, version=1,
                    confirmed=True, target_status="published")
        raw = episode("draft", 1, 2)
        raw["episode"]["series_id"] = MOVIE
        ctx = context(parent(2), raw)
        with self.assertRaises(ToolError) as caught:
            await transition(item, ctx)
        self.assertEqual(caught.exception.code, "invalid_response")
        self.assertEqual([x[0] for x in ctx.client.calls], ["GET", "GET"])

    async def test_mixed_batch_reports_uncertainty_and_safe_publication_errors(self):
        args = {"confirmed": True, "items": [dict(content_type="movie", content_id=MOVIE, version=1),
                                            dict(content_type="series", content_id=SERIES, version=2)]}
        ctx = context(snap("draft", 1), ToolError("timeout"), snap("published", 2), snap("draft", 2, SERIES),
                      ToolError("validation_error", status=422, fields=["video", "secret", "name"]))
        rows = (await batch_publish(args, ctx))["structuredContent"]["items"]
        self.assertEqual(rows[0]["current_status"], "published")
        self.assertEqual(rows[0]["commit_status"], "unknown")
        self.assertEqual(rows[1]["message"], "发布条件未满足：缺少名称，缺少可访问且受支持的视频。")

    async def test_oversized_conflict_is_definitely_rejected(self):
        """后端拒绝的状态码仍可信，不能因大响应正文而再次读取。"""
        ctx = context(snap("draft", 1), ToolError("response_too_large", status=409))
        with self.assertRaises(ToolError) as caught:
            await transition(movie("published"), ctx)
        self.assertEqual(caught.exception.code, "version_conflict")
        self.assertEqual([call[0] for call in ctx.client.calls], ["GET", "POST"])

    async def test_episode_readback_requires_parent_to_advance_with_child(self):
        """父版本比单集版本推进得更慢时，回查不可作为当前状态。"""
        item = dict(content_type="episode", content_id=EP, series_id=SERIES, season_id=SEASON, version=1,
                    confirmed=True, target_status="published")
        ctx = context(parent(3), episode("draft", 1, 3), ToolError("timeout"), episode("published", 3, 4))
        with self.assertRaises(ToolError) as caught:
            await transition(item, ctx)
        self.assertIsNone(caught.exception.details["current_series_version"])
        self.assertIsNone(caught.exception.details["current_status"])
        self.assertEqual(caught.exception.details["last_confirmed_series_version"], 3)
