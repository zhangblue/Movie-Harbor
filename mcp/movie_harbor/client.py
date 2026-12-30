"""网站客户端：校验目标地址、添加网站令牌、按块收发数据并翻译错误。"""

import asyncio
import json
import re
import secrets
from urllib.parse import unquote, urlsplit

import httpx

from .common import ToolError

# HTTP 客户端只接受四种内容成员的删除路径，不能借用此方法操作其他管理资源。
_ID = r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}"
_DELETE_PATH = re.compile(rf"/api/admin/(?:movies/{_ID}|series/{_ID}(?:/seasons/{_ID}(?:/episodes/{_ID})?)?)")


def website_error(status, payload, secret):
    """只信任约定的状态码与字段名，避免把后端内部诊断直接交给用户。"""
    # 错误响应有时是空文本；只有字典才可能包含结构化错误码。
    if not isinstance(payload, dict):
        payload = {}
    media_errors = {
        400: ("declared_size_invalid", "declared_size_mismatch"),
        500: ("media_replace_outcome_unknown", "media_replace_finalization_failed",
              "media_delete_failed", "media_delete_finalization_failed"),
        503: ("storage_capacity_unavailable",),
        507: ("storage_space_low",),
    }
    code = payload.get("code")
    if code not in media_errors.get(status, ()):
        codes = {401: "auth_required", 403: "forbidden", 404: "not_found", 409: "version_conflict",
                 413: "payload_too_large", 415: "unsupported_media", 422: "validation_error", 429: "rate_limited"}
        code = codes.get(status, "server_error" if 500 <= status < 600 else "http_error")
    # 只允许安全的字段名用于解释校验失败，例如 name、video。
    fields = payload.get("fields")
    if not isinstance(fields, list) or len(fields) > 32 or not all(
        isinstance(key, str) and re.fullmatch(r"[A-Za-z][A-Za-z0-9_.-]{0,63}", key)
        and secret not in key and not re.search("authorization|bearer", key, re.I) for key in fields
    ):
        fields = []
    return ToolError(code, status=status, fields=fields)


class WebsiteClient:
    """所有工具都经由这个对象访问网站，连接和请求头规则集中维护。"""

    def __init__(self, config, *, transport=None):
        self.config = config
        # 禁止重定向和系统代理，保证认证只发送到配置指定的网站。
        self.http = httpx.AsyncClient(timeout=config.timeout, trust_env=False,
                                      follow_redirects=False, transport=transport)

    async def close(self):
        """服务退出时释放连接池。"""
        await self.http.aclose()

    async def _request(self, method, path, **options):
        """校验请求，再对响应体设置上限，以免服务一次性读取过多数据。"""
        if not isinstance(path, str) or not path.startswith("/api/admin/") or re.search(r"[\\#\x00-\x20\x7f]", path):
            raise ToolError("invalid_path")
        # 把查询参数与路径分开。解码后再次检查，避免编码后的斜杠或 .. 绕过边界。
        pathname = urlsplit(path).path
        decoded = unquote(pathname)
        if (re.search("%2f", pathname, re.I) or re.search(r"[\\\x00-\x1f\x7f]", decoded)
                or any(part in {".", ".."} for part in decoded.split("/"))):
            raise ToolError("invalid_path")
        # 这一步发生在网站客户端内部。外部 MCP 请求不提供也拿不到这个令牌。
        headers = options.pop("headers", {})
        headers["Authorization"] = "Bearer " + self.config.api_key
        try:
            async with self.http.stream(method, self.config.base_url + path, headers=headers, **options) as response:
                # 错误通常只要几行诊断；成功的管理列表可能包含较多条目。
                limit = 16 * 1024 * 1024 if response.is_success else 64 * 1024
                # bytearray 可逐块增长，先检查大小再拼接。
                body = bytearray()
                async for chunk in response.aiter_bytes():
                    if len(body) + len(chunk) > limit:
                        raise ToolError("response_too_large", status=response.status_code)
                    body.extend(chunk)
                # 收齐所有字节之后才解析 JSON；空响应等价于 Python 的 None。
                try:
                    payload = json.loads(body) if body else None
                except (UnicodeError, ValueError):
                    if response.is_success:
                        raise ToolError("invalid_response") from None
                    payload = {}
                if not response.is_success:
                    raise website_error(response.status_code, payload, self.config.api_key)
                return payload
        except httpx.TimeoutException:
            raise ToolError("timeout") from None
        except httpx.HTTPError:
            raise ToolError("network_error") from None

    async def json(self, method, path, body=None):
        """向管理接口发送 JSON；超时单位已由配置从毫秒换算为秒。"""
        if method == "DELETE":
            if (not isinstance(path, str) or not _DELETE_PATH.fullmatch(path)
                    or not isinstance(body, dict) or body.keys() != {"version"}
                    or type(body["version"]) is not int or body["version"] <= 0):
                raise ToolError("invalid_path")
        elif method not in {"GET", "POST", "PATCH", "PUT"}:
            raise ToolError("invalid_path")
        try:
            async with asyncio.timeout(self.config.timeout):
                return await self._request(method, path, json=body)
        except TimeoutError:
            raise ToolError("timeout") from None

    async def upload(self, path, fields, file):
        """从已检查的文件句柄流式上传，区分文件改变与可能已经写入的情况。"""
        # 上传系统仅需要基本文件名，不能透露服务器的整个目录结构。
        name = file.upload_name or file.real_path.name
        if fields or re.search(r'[\r\n"\\\x00/]', name) or not re.fullmatch(r"[\w.+-]+/[\w.+-]+", file.mime_type):
            raise ToolError("file_changed")
        # multipart 边界分隔表单内的文件，声明的请求长度也要包括头和尾。
        # 调用这个客户端时再检查一次文件所属目录；即使上层工具误传了文件也会拒绝。
        # 字幕和海报只应来自输入目录；转换目录仅为视频上传提供额外读取权限。
        roots = self.config.allowed_roots
        video_slot = re.fullmatch(r"/api/admin/media/(movies|episodes)/[^/]+/video", urlsplit(path).path)
        if video_slot:
            roots = (*roots, self.config.generated_root)
        if not any(file.real_path.is_relative_to(root) for root in roots):
            raise ToolError("file_changed")
        boundary = "movie-harbor-" + secrets.token_hex(16)
        prefix = (f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\n'
                  f'Content-Type: {file.mime_type}\r\n\r\n').encode()
        suffix = f"\r\n--{boundary}--\r\n".encode()
        headers = {"Content-Type": f"multipart/form-data; boundary={boundary}",
                   "Content-Length": str(len(prefix) + file.size + len(suffix))}
        # 后端用这个独立字段做容量复核，不能把 multipart 边界也算进视频大小。
        if video_slot:
            headers["X-Media-Byte-Size"] = str(file.size)

        async def chunks():
            """每次只读取一块，await 让其他客户端在磁盘 I/O 期间仍能运行。"""
            with file.open() as stream:
                # yield 会把这段数据立即交给 HTTP 客户端，无需先把整部电影读入内存。
                yield prefix
                sent = 0
                while chunk := await asyncio.to_thread(stream.read, 256 * 1024):
                    # 对照最初检查时记录的大小，防止有人在上传期间追加数据。
                    sent += len(chunk)
                    if sent > file.size:
                        raise ToolError("file_changed")
                    yield chunk
                if sent != file.size:
                    raise ToolError("file_changed")
                # 核对路径仍指向原文件，再发送标志“表单结束”的后缀。
                file.revalidate()
                yield suffix

        response = await self._request("POST", path, headers=headers, content=chunks())
        try:
            file.revalidate()
        except (ToolError, OSError):
            # HTTP 已发送完成；客户端必须先查询目标版本再决定是否重试。
            raise ToolError("write_result_unknown") from None
        return response
