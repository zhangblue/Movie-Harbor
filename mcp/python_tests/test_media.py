"""验证 Python 媒体工具的真实转换、文件登记、上传前置条件和异常回查。"""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch
from uuid import uuid4

from movie_harbor import media
from movie_harbor.common import ToolError
from movie_harbor.contracts import validate_input, validate_output
from movie_harbor.media_files import check_file, delete_generated, generated_root, identity, record_generated
from movie_harbor.media_video import inspect_video


class MediaTests(unittest.IsolatedAsyncioTestCase):
    """每个案例独享一个允许目录、凭据目录和生成目录。"""

    def setUp(self):
        """构建模拟网站和临时路径，不读取真实用户的媒体文件。"""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.allowed = self.root / "media"
        self.allowed.mkdir()
        self.cfg = SimpleNamespace(allowed_roots=[self.allowed], generated_root=self.root / "generated",
                                   credential_directory=self.root / "credentials")
        self.client = SimpleNamespace(json=AsyncMock(), upload=AsyncMock())
        self.ctx = SimpleNamespace(config=self.cfg, client=self.client)
        self.movie, self.asset, self.old = (str(uuid4()) for _ in range(3))
        self.png = self.allowed / "海报.png"
        self.png.write_bytes(bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000049454e44ae426082"))

    async def call(self, name, **args):
        """从实际工具注册表进入，取出其结构化响应。"""
        return (await media.HANDLERS[name](args, self.ctx))["structuredContent"]

    def movie_detail(self, **changes):
        """构建满足管理端电影详情契约的原始快照。"""
        raw = dict(id=self.movie, name="电影", year=None, status="draft", version=1, is_private=False,
                   poster=None, duration_seconds=2, video=None, subtitle=None)
        return {**raw, **changes}

    @unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "需要 FFmpeg 和 FFprobe")
    async def test_real_conversion_registration_cleanup(self):
        """生成一个真正的视频，覆盖探测、转码、登记权限和按身份清理。"""
        source = self.allowed / "原视频 $(text).mkv"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=32x32:d=0.2",
                        "-c:v", "mpeg4", str(source)], check=True)
        inspected = await self.call("inspect_video", path=str(source))
        self.assertEqual(inspected["conversion_plan"]["video_mode"], "transcode")
        self.assertEqual(inspected["duration_seconds"], 1)
        self.assertFalse(inspected["compatibility"]["accepted"])
        with self.assertRaisesRegex(ToolError, "确认"):
            await self.call("convert_video", path=str(source), confirmed=False)
        data = await self.call("convert_video", path=str(source), confirmed=True)
        output = Path(data["output_path"])
        registry = self.cfg.credential_directory / "generated-files.json"
        self.assertEqual(registry.stat().st_mode & 0o777, 0o600)
        self.assertEqual(output.stat().st_mode & 0o777, 0o600)
        rec = json.loads(registry.read_text())["files"][0]
        self.assertEqual(rec["source"], {"path": str(source), "identity": inspected["identity"]})
        self.assertTrue((await self.call("delete_generated_video", path=str(output)))["deleted"])
        self.assertTrue(source.exists())
        self.assertFalse(output.exists())
        self.assertEqual(json.loads(registry.read_text())["files"], [])

    @unittest.skipUnless(shutil.which("ffmpeg") and shutil.which("ffprobe"), "需要 FFmpeg 和 FFprobe")
    async def test_first_upload_automatically_normalizes_incompatible_audio(self):
        """真实多音轨 MP4 无需确认，统一音轨后上传，原视频保留。"""
        source = self.allowed / "双音轨.mp4"
        subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=s=32x32:d=1",
                        "-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo",
                        "-f", "lavfi", "-i", "anullsrc=r=48000:cl=mono",
                        "-map", "0:v", "-map", "1:a", "-map", "2:a", "-t", "1",
                        "-c:v", "libx264", "-c:a", "aac",
                        "-metadata:s:a:0", "language=zho", "-metadata:s:a:1", "language=eng", str(source)], check=True)
        before = source.read_bytes()
        self.client.json.return_value = self.movie_detail()
        uploaded = []

        async def receive(_path, _fields, file):
            """检查真正传给网站的副本仍有两条独立音轨。"""
            self.assertNotEqual(file.real_path, source)
            self.assertEqual(file.upload_name, source.name)
            _, tracks = await inspect_video(file)
            audio = [t for t in tracks if t["type"] == "audio"]
            self.assertEqual(len(audio), 2)
            self.assertEqual([t["tags"]["language"] for t in audio], ["zho", "eng"])
            self.assertEqual([t["sample_rate"] for t in audio], ["48000", "48000"])
            self.assertEqual([t["channels"] for t in audio], [2, 2])
            uploaded.append(file.real_path)
            return dict(id=self.asset, version=2, mime_type=file.mime_type, byte_size=file.size)

        self.client.upload.side_effect = receive
        with (patch.object(media, "require_capacity", new_callable=AsyncMock) as capacity,
              patch.object(media, "notify_audio", new_callable=AsyncMock, create=True) as notice):
            args = validate_input("upload_movie_video", dict(movie_id=self.movie, path=str(source), version=1))
            data = validate_output("upload_movie_video", await self.call("upload_movie_video", **args))
        self.assertTrue(data["audio_normalized"])
        self.assertTrue(data["generated_file_deleted"])
        self.assertEqual(capacity.await_args.args[0].real_path, uploaded[0])
        self.assertEqual(notice.await_count, 2)
        self.assertEqual(source.read_bytes(), before)
        self.assertFalse(uploaded[0].exists())
        self.client.upload.assert_awaited_once()

    async def test_reject_changed_and_unregistered_files(self):
        """旧版登记册中的原路径、设备号和 inode 必须同时匹配。"""
        root = generated_root(self.cfg)
        output = root / "old-output.mp4"
        output.write_bytes(b"old data")
        self.cfg.credential_directory.mkdir(mode=0o700)
        rec = dict(path=str(output), identity=identity(output.stat()), source=dict(path=str(self.png), identity=identity(self.png.stat())))
        registry = self.cfg.credential_directory / "generated-files.json"
        registry.write_text(json.dumps({"version": 1, "files": [rec]}))
        registry.chmod(0o600)
        other = root / "different.mp4"
        other.write_bytes(b"old data")
        os.replace(other, output)
        with self.assertRaisesRegex(ToolError, "身份"):
            delete_generated(output, self.cfg)
        with self.assertRaisesRegex(ToolError, "不是 MCP"):
            delete_generated(self.png, self.cfg)
        self.assertTrue(output.exists())
        registry.chmod(0o644)
        with self.assertRaisesRegex(ToolError, "权限"):
            delete_generated(output, self.cfg)

    async def test_symlink_and_poster_validation(self):
        """同时覆盖软链接越界、检查后替换、图片伪装与有效海报暂存。"""
        outside = self.root / "outside"
        outside.write_bytes(b"private")
        link = self.allowed / "fake.jpg"
        link.symlink_to(outside)
        with self.assertRaisesRegex(ToolError, "允许目录"):
            await self.call("validate_poster", path=str(link))
        link.unlink()
        link.write_bytes(self.png.read_bytes())
        with self.assertRaisesRegex(ToolError, "扩展名"):
            await self.call("stage_poster", path=str(link), confirmed=True)
        self.client.upload.assert_not_awaited()
        self.client.upload.return_value = dict(token="abc", format="png", byte_size=self.png.stat().st_size,
                                               expires_at="2026-12-10T10:00:00+00:00")
        data = await self.call("stage_poster", path=str(self.png), confirmed=True)
        self.assertEqual(data["staged_poster_token"], "abc")
        checked = self.client.upload.await_args.args[2]
        self.assertEqual(checked.mime_type, "image/png")
        checked.real_path.unlink()
        checked.real_path.symlink_to(outside)
        with self.assertRaises(ToolError):
            checked.open()

    async def test_poster_reconciles_once_after_finalization(self):
        """数据库提交后收尾失败时，回查新海报与推进一次的版本。"""
        before = dict(id=self.movie, version=1, poster={"id": self.old}, status="draft")
        after = dict(before, version=2, poster={"id": self.asset})
        self.client.json.side_effect = [before, after]
        self.client.upload.side_effect = ToolError("media_replace_finalization_failed")
        with self.assertRaises(ToolError) as error:
            await self.call("set_content_poster", content_type="movie", content_id=self.movie,
                            version=1, confirmed=True, path=str(self.png))
        self.assertEqual(error.exception.details["commit_status"], "committed")
        self.assertEqual(error.exception.details["current_poster_id"], self.asset)
        self.assertEqual(self.client.upload.await_count, 1)

    async def test_episode_subtitle_versions_and_slot_intent(self):
        """单集字幕保留父级和本级并发版本，同一次写入只能推进各一次。"""
        series, season, episode = (str(uuid4()) for _ in range(3))
        file = self.allowed / "字幕.ass"
        file.write_text("[Script Info]")
        detail = dict(series_id=series, series_version=5, episode=dict(id=episode, season_id=season, number=1,
                      name="集", version=2, status="draft", duration_seconds=1, video=None, subtitle={"id": self.old}))
        self.client.json.return_value = detail
        args = dict(series_id=series, season_id=season, episode_id=episode, series_version=5, version=2,
                    path=str(file), confirmed=True)
        with self.assertRaisesRegex(ToolError, "replace"):
            await self.call("upload_episode_subtitle", **args)
        with self.assertRaises(ToolError) as mismatch:
            await self.call("upload_episode_subtitle", **dict(args, series_version=1, replace=True))
        self.assertEqual(mismatch.exception.code, "version_conflict")
        self.client.upload.assert_not_awaited()
        self.client.upload.return_value = dict(id=self.asset, version=3, series_version=6, mime_type="text/x-ass", byte_size=file.stat().st_size)
        data = await self.call("upload_episode_subtitle", **args, replace=True)
        self.assertEqual((data["version"], data["series_version"], data["media_id"]), (3, 6, self.asset))
        self.assertTrue(self.client.upload.await_args.args[0].endswith("version=2&series_version=5"))

    async def test_subtitle_transition_failure_preserves_draft_version(self):
        """字幕请求丢失回执时，仍报告先前已经确认的草稿版本。"""
        file = self.allowed / "字幕.vtt"
        file.write_text("WEBVTT\n")
        self.client.json.return_value = self.movie_detail(status="published")
        self.client.upload.side_effect = ToolError("network_error")
        with patch("movie_harbor.lifecycle.transition", new_callable=AsyncMock) as transition:
            transition.return_value = {"structuredContent": {"status": "draft", "version": 3}}
            with self.assertRaises(ToolError) as err:
                await self.call("upload_movie_subtitle", path=str(file), movie_id=self.movie, confirmed=True, version=1)
        self.assertEqual(err.exception.code, "write_result_unknown")
        self.assertEqual(err.exception.details, dict(last_confirmed_status="draft", last_confirmed_version=3))
        self.assertTrue(self.client.upload.await_args.args[0].endswith("version=3"))

    async def test_capacity_precedes_video_upload_and_invalid_receipt_retains_output(self):
        """容量不足阻止写入；成功与回执丢失分别触发清理和保留。"""
        output = generated_root(self.cfg) / "from-converter.mp4"
        output.write_bytes(b"data")
        record_generated(output, check_file(self.png, [self.allowed]), self.cfg)
        args = dict(movie_id=self.movie, path=str(output), version=1, confirmed=True)
        inspected = {"container": "mp4", "compatibility": {"accepted": True}}
        volume = dict(available_bytes=13, reserve_bytes=10, accepts_uploads=True)
        with (patch.object(media, "inspect_video", new_callable=AsyncMock, return_value=(inspected, [])),
              patch("movie_harbor.content_catalog.get_system_overview", new_callable=AsyncMock) as overview):
            overview.return_value = {"structuredContent": {"volumes": [volume]}}
            with self.assertRaises(ToolError) as low:
                await self.call("upload_movie_video", **args)
            self.assertEqual(low.exception.details["shortfall_bytes"], 1)
            self.client.json.assert_not_awaited()
            volume["available_bytes"] = 14
            self.client.json.return_value = self.movie_detail()
            self.client.upload.return_value = dict(id=self.asset, version=2, mime_type="video/mp4", byte_size=6)
            with self.assertRaises(ToolError) as bad:
                await self.call("upload_movie_video", **args)
            self.assertEqual(bad.exception.code, "invalid_response")
            self.assertTrue(output.exists())
            self.client.upload.return_value["byte_size"] = 4
            data = await self.call("upload_movie_video", **args)
            self.assertTrue(data["generated_file_deleted"])
            self.assertFalse(output.exists())

    async def test_inspection_handles_attached_picture_and_image_subtitles(self):
        """忽略封面轨并拒绝图像字幕，保持 FFprobe 的原始流索引。"""
        raw = {"streams": [
            dict(index=0, codec_type="video", codec_name="png", disposition={"attached_pic": 1}),
            dict(index=2, codec_type="video", codec_name="h264", pix_fmt="yuv420p"),
            dict(index=4, codec_type="subtitle", codec_name="dvd_subtitle"),
        ]}
        with patch("movie_harbor.media_video.run_process", new_callable=AsyncMock, return_value=json.dumps(raw)):
            inspected, _ = await inspect_video(check_file(self.png, self.cfg.allowed_roots))
        self.assertEqual(inspected["video"]["index"], 2)
        self.assertIsNone(inspected["conversion_plan"])
        self.assertIn("图像字幕", inspected["compatibility"]["reasons"][0])

    async def test_movie_replacement_and_episode_video_versions(self):
        """首次上传与替换使用独立入口，单集回执同时核对父剧集版本。"""
        path = self.allowed / "视频.webm"
        path.write_bytes(b"sample")
        upload = dict(path=str(path), version=1, confirmed=True)
        metadata = {"container": "webm", "compatibility": {"accepted": True}}
        with (patch.object(media, "inspect_video", new_callable=AsyncMock, return_value=(metadata, [])),
              patch.object(media, "require_capacity", new_callable=AsyncMock)):
            self.client.json.return_value = self.movie_detail(video={"id": self.old})
            with self.assertRaisesRegex(ToolError, "replace_movie_video"):
                await self.call("upload_movie_video", movie_id=self.movie, **upload)
            self.client.upload.return_value = dict(id=self.asset, version=2, mime_type="video/webm", byte_size=6)
            replaced = await self.call("replace_movie_video", movie_id=self.movie, **upload)
            self.assertEqual(replaced["media_id"], self.asset)
            self.assertFalse(replaced["generated_file_deleted"])
            series, season, episode = (str(uuid4()) for _ in range(3))
            target = dict(id=episode, season_id=season, number=1, name="集", version=1,
                          status="draft", duration_seconds=1, video=None)
            self.client.json.return_value = dict(series_id=series, series_version=7, episode=target)
            request = dict(series_id=series, season_id=season, episode_id=episode, **upload)
            self.client.upload.return_value["series_version"] = 8
            data = await self.call("upload_episode_video", **request)
            self.assertEqual(data["series_version"], 8)
            self.assertIn("series_version=7", self.client.upload.await_args.args[0])
            target["video"] = {"id": self.old}
            self.client.upload.return_value["series_version"] = 10
            with self.assertRaises(ToolError) as invalid:
                await self.call("replace_episode_video", **request)
            self.assertEqual(invalid.exception.code, "invalid_response")
            self.assertTrue(path.exists())

    async def test_generated_root_cannot_be_retargeted(self):
        """已登记的文件即使跟着目录移动，也不能通过后来建立的链接清理。"""
        root = generated_root(self.cfg)
        output = root / "output.mp4"
        output.write_bytes(b"video")
        record_generated(output, check_file(self.png, [self.allowed]), self.cfg)
        moved = self.root / "elsewhere"
        root.rename(moved)
        root.symlink_to(moved, target_is_directory=True)
        with self.assertRaisesRegex(ToolError, "生成目录"):
            delete_generated(output, self.cfg)
        self.assertTrue((moved / output.name).exists())

    async def test_valid_poster_formats_and_successful_set(self):
        """JPEG 与 WebP 按头尾及块大小校验，设置海报回执只公开声明的字段。"""
        jpeg = self.allowed / "poster.JPEG"
        jpeg.write_bytes(bytes.fromhex("ffd8ffe000044a46ffd9"))
        self.assertEqual((await self.call("validate_poster", path=str(jpeg)))["mime_type"], "image/jpeg")
        webp = self.allowed / "poster.webp"
        webp.write_bytes(b"RIFF" + (16).to_bytes(4, "little") + b"WEBPVP8 " + (4).to_bytes(4, "little") + b"data")
        self.assertEqual((await self.call("validate_poster", path=str(webp)))["format"], "webp")
        self.client.json.return_value = dict(id=self.movie, version=1, status="draft", poster=None)
        self.client.upload.return_value = dict(id=self.asset, version=2, mime_type="image/webp", byte_size=24, secret="unused")
        data = await self.call("set_content_poster", content_type="series", content_id=self.movie, confirmed=True,
                               path=str(webp), version=1)
        self.assertEqual(data["action"], "added")
        self.assertNotIn("secret", data)
        self.assertIn("/series/", self.client.upload.await_args.args[0])
