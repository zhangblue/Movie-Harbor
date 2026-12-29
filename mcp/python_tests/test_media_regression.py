"""对照旧版媒体工具验证选轨、路径分类、登记册和上传失败后的处理。"""

import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

from movie_harbor import media, media_video
from movie_harbor.common import ToolError
from movie_harbor.media_files import check_file, registry


class MediaRegressionTests(unittest.IsolatedAsyncioTestCase):
    """所有文件和记录均写在独立的临时目录内。"""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.source = self.root / "source"
        self.output = self.root / "output"
        self.source.mkdir()
        self.output.mkdir()
        self.config = SimpleNamespace(
            allowed_roots=[self.source], generated_root=self.output,
            credential_directory=self.root / "registry",
        )
        self.client = SimpleNamespace(json=AsyncMock(), upload=AsyncMock())
        self.ctx = SimpleNamespace(config=self.config, client=self.client)

    async def test_sparse_multitrack_indices_and_disposition(self):
        """非连续的输入编号映射到连续输出轨道，逐轨保留语言、标题和标志。"""
        path = self.source / "多音轨.mkv"
        path.touch()
        probe = {"format": {"duration": True}, "streams": [
            dict(index=1, codec_type="video", codec_name="png", disposition={"attached_pic": 1}),
            dict(index=3, codec_type="video", codec_name="h264", pix_fmt="yuv420p", disposition={"attached_pic": False}),
            dict(index=5, codec_type="audio", codec_name="aac", tags={"language": "zho"}),
            dict(index=9, codec_type="audio", codec_name=321, tags={"title": "导评"}, disposition={"comment": 1}),
            dict(index=11, codec_type="subtitle", codec_name="subrip", disposition={"forced": 1, "default": True}),
        ]}
        with patch.object(media_video, "run_process", new=AsyncMock(return_value=json.dumps(probe))):
            info, tracks = await media_video.inspect_video(check_file(path, [self.source]))
        self.assertIsNone(info["duration_seconds"])
        self.assertEqual(info["video"]["index"], 3)
        self.assertEqual(info["audio_tracks"][1], dict(index=9, codec=None, title="导评", language=None))
        self.assertEqual(info["conversion_plan"]["required_encoders"], ["aac", "mov_text"])
        args = media_video.conversion_args("input", tracks, "output")
        self.assertEqual([args[i + 1] for i, key in enumerate(args) if key == "-map"], ["0:3", "0:5", "0:9", "0:11"])
        for key, value in (("-c:a:0", "copy"), ("-c:a:1", "aac"), ("-disposition:a:1", "comment"),
                           ("-disposition:s:0", "forced"), ("-map_chapters", "0")):
            self.assertEqual(args[args.index(key) + 1], value)

    def test_equal_displayed_surround_channels_can_hide_an_incompatible_configuration(self):
        """同为 AAC-LC 5.1，标准声道码和 PCE 也要识别为需转换。"""
        surround = dict(type="audio", codec="aac", profile="LC", sample_rate="48000",
                        channels=6, channel_layout="5.1", extradata="\n00000000: 11b0 56e5 00  ...\n")
        pce = dict(surround, extradata="\n00000000: 1180 04c8 0500 0108  ...\n")
        self.assertFalse(media_video.needs_audio_normalization([surround, dict(surround)]))
        self.assertTrue(media_video.needs_audio_normalization([surround, pce]))
        self.assertFalse(media_video.needs_audio_normalization([pce]))

    async def test_probe_failure_explains_inspection_without_echoing_details(self):
        """探测失败提供单步诊断，原始错误中的媒体标签不外泄。"""
        path = self.source / "普通视频.mp4"
        path.touch()
        failure = ToolError("validation_error", "本地测试诊断")
        with (patch.object(media_video, "run_process", new=AsyncMock(side_effect=failure)),
              self.assertRaisesRegex(ToolError, "视频探测失败") as raised):
            await media_video.inspect_video(check_file(path, [self.source]))
        self.assertNotIn("本地测试诊断", str(raised.exception))

    async def test_generated_classification_with_parent_components(self):
        """请求路径包含上级目录时，使用标准化路径选择来源或生成目录。"""
        file = self.source / "原视频.mp4"
        file.touch()
        generated = self.output / "转码.mp4"
        generated.touch()
        inspection = ({"compatibility": {"accepted": True}, "container": "mp4"}, [])
        with (patch.object(media, "inspect_video", new=AsyncMock(return_value=inspection)),
              patch.object(media, "require_capacity", new=AsyncMock())):
            for path, expected, actual in ((self.source / ".." / "output" / generated.name, True, generated),
                                            (self.output / ".." / "source" / file.name, False, file)):
                checked, is_generated, preparation = await media.prepare_file(str(path), self.ctx, subtitle=False)
                self.assertEqual(is_generated, expected)
                self.assertIsNone(preparation)
                self.assertEqual(checked.real_path, actual)

    def test_invalid_registry_numbers_block_all_updates(self):
        """损坏登记册不能被当作可修改的删除授权，即使损坏的是别的记录。"""
        directory = self.config.credential_directory
        directory.mkdir(mode=0o700)
        path = directory / "generated-files.json"
        ident = dict(dev="1", ino="2", size=1, mtime_ms=2.5)
        for changes in ({"mtime_ms": float("nan")}, {"size": 2**53}):
            row = dict(path="old", identity=ident, source=dict(path="source", identity={**ident, **changes}))
            original = json.dumps({"version": 1, "files": [row]})
            path.write_text(original)
            path.chmod(0o600)
            with self.assertRaisesRegex(ToolError, "登记|记录"):
                with registry(self.config):
                    self.fail("损坏登记册不应允许修改")
            self.assertEqual(path.read_text(), original)

    async def test_unknown_subtitle_receipt_gives_manual_review_instructions(self):
        """已发送字幕的结果不明确时，只提示回查版本并保留原字幕。"""
        path = self.source / "字幕.vtt"
        path.write_text("WEBVTT\n")
        movie_id = "aaaaaaaa-0000-0000-0000-000000000001"
        self.client.json.return_value = dict(id=movie_id, name="电影", year=None, duration_seconds=None,
                                             version=2, status="draft", is_private=False, poster=None, video=None, subtitle=None)
        self.client.upload.side_effect = ToolError("timeout")
        with self.assertRaisesRegex(ToolError, "管理后台.*核对.*字幕.*重新查询.*版本") as raised:
            await media.HANDLERS["upload_movie_subtitle"](dict(path=str(path), movie_id=movie_id,
                                                               version=2, confirmed=True), self.ctx)
        self.assertEqual(raised.exception.code, "write_result_unknown")
        self.client.upload.assert_awaited_once()
        self.assertTrue(path.exists())
