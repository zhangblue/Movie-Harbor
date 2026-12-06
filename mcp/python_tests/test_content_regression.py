"""对照旧维护、内容和 MCP 协议测试，覆盖失败恢复的分支与实际工具契约。"""
import asyncio
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock

from movie_harbor.common import ToolError
from movie_harbor.content import update_content_synopsis
from movie_harbor.contracts import validate_output
from movie_harbor.lifecycle import batch_publish, set_visibility, transition

from test_content import EPISODE, MOVIE, SEASON, SERIES, episode, movie, overview, series


def context(*responses):
    """依次模拟后端回执，并保留全部 HTTP 调用供断言。"""
    return SimpleNamespace(client=SimpleNamespace(json=AsyncMock(side_effect=responses)))


def calls(ctx):
    """只提取方法顺序，以便识别自动重试和多余回查。"""
    return [call.args[0] for call in ctx.client.json.await_args_list]


class MaintenanceRegressionTests(unittest.IsolatedAsyncioTestCase):
    """区分拒绝、未知提交、已完成一半与用户取消。"""

    async def test_uncertain_writes_use_one_read_and_expose_only_verified_evidence(self):
        """模拟超时、无效回执与底层意外中断，已读到目标值也不能冒认本次成功。"""
        before = dict(id=MOVIE, version=2, status="published", is_private=False)
        after = dict(id=MOVIE, version=3, status="archived", is_private=True)
        for handler, change, method, field in (
            (set_visibility, {"visibility": "private"}, "PUT", "visibility"),
            (transition, {"target_status": "draft"}, "POST", "status"),
        ):
            args = dict(content_type="movie", content_id=MOVIE, version=2, confirmed=True, **change)
            for failure, expected in (
                (ToolError("timeout"), "write_result_unknown"),
                (ToolError("response_too_large", status=200), "write_result_unknown"),
                (ToolError("server_error", status=503), "write_result_unknown"),
                (OSError("internal transport diagnostic"), "write_result_unknown"),
                (dict(after, version=8), "invalid_response"),
                (dict(after, id=SERIES), "invalid_response"),
            ):
                with self.subTest(tool=handler.__name__, failure=failure):
                    ctx = context(before, failure, after)
                    with self.assertRaises(ToolError) as error:
                        await handler(args, ctx)
                    evidence = error.exception.as_result()["structuredContent"]
                    self.assertEqual(calls(ctx), ["GET", method, "GET"])
                    self.assertEqual(evidence["code"], expected)
                    self.assertEqual(evidence["commit_status"], "unknown")
                    self.assertEqual(evidence["current_version"], 3)
                    self.assertEqual(evidence["current_" + field], "private" if field == "visibility" else "archived")
                    self.assertNotIn("internal", str(error.exception.as_result()))
            ctx = context(before, ToolError("timeout"), RuntimeError("internal readback error"))
            with self.assertRaises(ToolError) as error:
                await handler(args, ctx)
            self.assertIsNone(error.exception.details["current_version"])
            self.assertEqual(error.exception.details["last_confirmed_version"], 2)

    async def test_oversize_client_rejection_and_known_publish_fields(self):
        """过大错误正文仍按 HTTP 状态识别拒绝，422 只翻译已知字段。"""
        args = dict(content_type="movie", content_id=MOVIE, version=2, confirmed=True, target_status="published")
        for failure, expected in ((ToolError("response_too_large", status=409), "version_conflict"),
                                  (ToolError("validation_error", status=422, fields=["name", "video", "unknown_field"]), "validation_error")):
            with self.subTest(code=expected):
                ctx = context(movie(), failure)
                with self.assertRaises(ToolError) as error:
                    await transition(args, ctx)
                self.assertEqual(error.exception.code, expected)
                self.assertEqual(calls(ctx), ["GET", "POST"])
                if expected == "validation_error":
                    self.assertIn("缺少名称", str(error.exception))
                    self.assertIn("视频", str(error.exception))
                    self.assertNotIn("unknown_field", str(error.exception))

    async def test_partial_episode_checks_parent_version_and_stale_readback(self):
        """单集已归档后第二步中断，回查的父版本必须足以解释单集增量。"""
        args = dict(content_type="episode", content_id=EPISODE, series_id=SERIES, season_id=SEASON,
                    target_status="draft", version=2, confirmed=True)
        before = dict(episode=episode(version=2, status="published"), series_version=5)
        archived = dict(episode=episode(version=3, status="archived"), series_version=6)
        for parent_version in (6, 7, 9):
            ctx = context(series(version=5), before, archived, ToolError("network_error"),
                          dict(episode=episode(version=4, status="draft"), series_version=parent_version))
            with self.assertRaises(ToolError) as error:
                await transition(args, ctx)
            self.assertEqual(calls(ctx), ["GET", "GET", "POST", "POST", "GET"])
            evidence = error.exception.as_result()["structuredContent"]
            self.assertEqual(evidence["code"], "partial_transition")
            self.assertEqual(evidence["last_confirmed_series_version"], 6)
            self.assertEqual(evidence["last_confirmed_status"], "archived")
            self.assertEqual(evidence["current_series_version"], parent_version if parent_version >= 7 else None)
            self.assertEqual(evidence["current_version"], 4 if parent_version >= 7 else None)

    async def test_batch_preserves_one_uncertain_write_then_continues_in_order(self):
        """批量失败项只公开允许的恢复字段，随后仍能报告独立目标已经发布。"""
        inputs = [dict(content_type="movie", content_id=MOVIE, version=2), dict(content_type="series", content_id=SERIES, version=4)]
        ctx = context(movie(), ToolError("timeout"), movie(version=3, status="published"), series(version=4, status="published"))
        response = await batch_publish({"items": inputs, "confirmed": True}, ctx)
        rows = validate_output("batch_publish_content", response["structuredContent"])["items"]
        self.assertEqual(calls(ctx), ["GET", "POST", "GET", "GET"])
        self.assertEqual([row["outcome"] for row in rows], ["failed", "already_published"])
        self.assertEqual(set(rows[0]), {"content_type", "content_id", "outcome", "code", "message", "commit_status",
                                        "current_version", "current_status"})

    async def test_cancelled_batch_does_not_start_write_or_read_other_targets(self):
        """取消会停止当前协程，不能被未知写入或批量逐项失败处理吞掉。"""
        ctx = context(asyncio.CancelledError())
        items = [dict(content_type="movie", content_id=MOVIE, version=2), dict(content_type="series", content_id=SERIES, version=3)]
        with self.assertRaises(asyncio.CancelledError):
            await batch_publish(dict(confirmed=True, items=items), ctx)
        self.assertEqual(calls(ctx), ["GET"])

    async def test_synopsis_lost_response_requires_exact_saved_text_and_readback_version(self):
        """简介回读必须同时匹配文本、状态、目标与版本，且不能重发写入。"""
        args = dict(content_type="movie", content_id=MOVIE, version=2, synopsis=" 新简介 ")
        for readback, code in ((movie(version=3, synopsis="新简介"), None),
                               (movie(version=3, synopsis="其他修改"), "version_conflict"),
                               (movie(version=4, synopsis="新简介"), "version_conflict"),
                               (movie(version=3, synopsis="新简介", id=SERIES), "invalid_response"),
                               (OSError("internal readback diagnostic"), "invalid_response")):
            with self.subTest(readback=readback):
                ctx = context(movie(), ToolError("network_error"), readback)
                if code is None:
                    self.assertEqual((await update_content_synopsis(args, ctx))["structuredContent"]["version"], 3)
                else:
                    with self.assertRaises(ToolError) as error:
                        await update_content_synopsis(args, ctx)
                    self.assertEqual(error.exception.code, code)
                    self.assertNotIn("internal", str(error.exception))
                self.assertEqual(calls(ctx), ["GET", "PATCH", "GET"])
                self.assertEqual(ctx.client.json.await_args_list[1].args[2], {"version": 2, "synopsis": "新简介"})

    def test_overview_dynamic_fields_and_datetime_contract(self):
        """保留后端版本后缀和日期偏移，拒绝非法日期、额外告警数据及超界计数。"""
        valid = overview()
        valid.update(sampled_at="2024-02-29T12:34:56.123456+08:00", application_version="1.2.3-beta.2+build.7")
        self.assertEqual(validate_output("get_system_overview", valid), valid)
        invalid = [
            dict(valid, sampled_at="2025-02-29T12:34:56Z"),
            dict(valid, sampled_at="2024-02-29T12:34:56"),
            dict(valid, warnings=[dict(valid["warnings"][0], path="/internal")]),
            dict(valid, volumes=[]), dict(valid, volumes=valid["volumes"] * 2),
            dict(valid, counts=dict(valid["counts"], active_viewer_users=2**53)),
        ]
        for instance in invalid:
            with self.assertRaises(ToolError) as error:
                validate_output("get_system_overview", instance)
            self.assertEqual(error.exception.code, "invalid_response")
