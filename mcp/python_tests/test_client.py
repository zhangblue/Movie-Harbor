"""在本机模拟网站的响应，验证认证目标、文件身份和有界的错误处理。"""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import httpx

from movie_harbor.client import WebsiteClient
from movie_harbor.common import ToolError
from movie_harbor.config import Config, load_config
from movie_harbor.media_files import check_file


class ConfigTests(unittest.TestCase):
    def test_private_credentials_and_paths(self):
        """加载合法配置，再依次测试权限、软链接、URL 与毫秒数边界。"""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            creds, settings = root / "key", root / "config"
            creds.write_text("MOVIE_HARBOR_MCP_API_KEY=mhmcp_example\n")
            creds.chmod(0o600)
            base = f'MOVIE_HARBOR_BASE_URL=http://example.test/\nMOVIE_HARBOR_MCP_CREDENTIALS={creds}\nMOVIE_HARBOR_MCP_ALLOWED_ROOTS_JSON=["{root}"]\n'
            settings.write_text(base)
            with patch.dict(os.environ, MOVIE_HARBOR_MCP_CONFIG=str(settings)):
                config = load_config()
                self.assertEqual(config.allowed_roots, (root,))
                self.assertNotIn("mhmcp_example", repr(config))
                for change in ("MOVIE_HARBOR_BASE_URL=http://user:secret@example.test/",
                               "MOVIE_HARBOR_BASE_URL=https://example.test/wrong",
                               "MOVIE_HARBOR_MCP_REQUEST_TIMEOUT_MS=0", "MOVIE_HARBOR_MCP_ALLOWED_ROOTS_JSON={}"):
                    settings.write_text(base + change)
                    with self.subTest(change=change), self.assertRaises(ValueError):
                        load_config()
                settings.write_text(base)
                creds.chmod(0o644)
                with self.assertRaises(ValueError):
                    load_config()
                creds.unlink()
                creds.symlink_to(settings)
                with self.assertRaises(OSError):
                    load_config()


class ClientTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        """每个测试使用自己的源目录、生成目录和模拟网站。"""
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name).resolve()
        self.inbox = self.root / "inbox"
        self.inbox.mkdir()
        self.generated = self.root / "generated"
        self.generated.mkdir()
        self.sent = []
        self.status, self.payload = 200, b'{"ok":true}'

        async def website(request):
            self.sent.append((request, await request.aread()))
            return httpx.Response(self.status, content=self.payload)

        config = Config("http://example.test", "mhmcp_secret", self.root, (self.inbox,), self.generated, 1)
        self.client = WebsiteClient(config, transport=httpx.MockTransport(website))
        self.addAsyncCleanup(self.client.close)

    async def test_delete_only_versioned_content(self):
        """只允许删除精确的内容路径，保留版本和媒体收尾错误。"""
        path = "/api/admin/movies/aaaaaaaa-0000-0000-0000-000000000001"
        for invalid in (path + "/archive", "/api/admin/genres", path + "?all=1"):
            with self.assertRaises(ToolError):
                await self.client.json("DELETE", invalid, {"version": 1})
        self.assertFalse(self.sent)
        self.status, self.payload = 500, b'{"code":"media_delete_finalization_failed"}'
        with self.assertRaises(ToolError) as raised:
            await self.client.json("DELETE", path, {"version": 1})
        self.assertEqual(raised.exception.code, "media_delete_finalization_failed")
        self.assertEqual(self.sent[0][0].method, "DELETE")
        self.assertEqual(self.sent[0][1], b'{"version":1}')

    async def test_error_mapping(self):
        """只公开固定错误码与有限字段名；不会回显网站返回的任意原文。"""
        for status, payload, code, fields in [
            (401, b'secret', 'auth_required', []),
            (422, b'{"fields":["video"]}', 'validation_error', ["video"]),
            (422, b'{"fields":["video","mhmcp_secret"]}', 'validation_error', []),
            (507, b'{"code":"storage_space_low"}', 'storage_space_low', []),
            (200, b'invalid', 'invalid_response', []),
            (400, b'a' * 65537, 'response_too_large', []),
        ]:
            self.status, self.payload = status, payload
            with self.subTest(status=status), self.assertRaises(ToolError) as raised:
                await self.client.json("GET", "/api/admin/genres")
            self.assertEqual((raised.exception.code, raised.exception.fields), (code, fields))
            self.assertNotIn("secret", str(raised.exception))

    async def test_multipart_size_and_identity(self):
        """实际读取 multipart，检查声明的视频大小只包含文件，且源文件保持不变。"""
        path = self.inbox / "样片.mp4"
        path.write_bytes(b"video-bytes")
        file = check_file(path, (self.inbox,))
        file.mime_type = "video/mp4"
        endpoint = "/api/admin/media/movies/id/video?version=2"
        self.assertEqual(await self.client.upload(endpoint, {}, file), {"ok":True})
        request, data = self.sent[0]
        self.assertEqual(int(request.headers["content-length"]), len(data))
        self.assertEqual(int(request.headers["x-media-byte-size"]), file.size)
        self.assertIn(path.read_bytes(), data)
        path.rename(self.inbox / "old.mp4")
        path.write_bytes(b"new")
        with self.assertRaises(ToolError) as raised:
            await self.client.upload(endpoint, {}, file)
        self.assertEqual(raised.exception.code, "file_changed")
        self.assertEqual(len(self.sent), 1)

    async def test_subtitle_cannot_use_generated_root(self):
        path = self.generated / "generated.vtt"
        path.write_text("WEBVTT")
        file = check_file(path, (self.generated,))
        file.mime_type = "text/vtt"
        with self.assertRaises(ToolError):
            await self.client.upload("/api/admin/media/movies/id/subtitle", {}, file)
        self.assertFalse(self.sent)
