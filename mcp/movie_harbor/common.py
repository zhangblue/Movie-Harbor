"""定义工具之间共享的结果格式和可向客户端展示的错误。"""
from contextvars import ContextVar

# 每次调用独享通知回调，不把并发上传的进度混到其他客户端。
tool_progress = ContextVar("tool_progress", default=None)

# 仅展示本地维护的中文提示，网站返回的原始错误可能含路径或密钥。
MESSAGES = {
    "auth_required": "认证失败，请检查 MCP 凭据",
    "forbidden": "当前凭据无权执行此操作",
    "not_found": "请求的内容不存在",
    "version_conflict": "内容版本已变化，请重新读取后重试",
    "payload_too_large": "上传文件超过大小限制",
    "unsupported_media": "不支持此媒体格式",
    "validation_error": "请求内容未通过校验",
    "rate_limited": "请求过于频繁，请稍后重试",
    "server_error": "服务端处理失败，请稍后重试",
    "storage_capacity_unavailable": "无法读取媒体卷容量，暂时不能上传视频",
    "storage_space_low": "媒体卷未接受本次上传，请核对可用空间和预留空间",
    "declared_size_invalid": "视频声明大小无效，请重新检查文件",
    "declared_size_mismatch": "视频实际字节数与声明大小不符，请重新检查文件",
    "media_replace_outcome_unknown": "服务端无法确认媒体写入结果，请重新查询目标视频和版本",
    "media_replace_finalization_failed": "服务端已提交媒体写入，但收尾失败，请查询最新媒体和版本",
    "http_error": "服务端拒绝了请求",
    "write_result_unknown": "写入结果待确认，请重新查询目标和版本",
    "network_error": "连接中断或请求已取消",
    "timeout": "请求超时，请检查服务连接",
    "invalid_response": "服务端返回的数据格式无效",
    "response_too_large": "服务端响应超过大小限制",
    "invalid_path": "请求路径必须位于受控管理接口内",
    "file_changed": "文件已经变化或不可读取，请重新检查",
}


class ToolError(Exception):
    """工具可预期的失败：机器读 code，人读 message。"""

    def __init__(self, code, message=None, details=None, *, status=None, fields=()):
        # 保留稳定的错误码，客户端可以据此决定是否要重新读取版本。
        self.code = code
        self.message = message or MESSAGES.get(code, "操作失败，请重新检查目标")
        # 网站能确认写入到哪一步时，调用方可用 details 核对结果。
        self.details = dict(details or {})
        self.status = status
        self.fields = list(fields)
        # 把中文提示传给 Python 的异常基类，打印异常时也能读到这条说明。
        super().__init__(self.message)

    def as_result(self):
        """把异常变成 MCP 工具错误；连接本身仍可继续使用。"""
        data = result({"code": self.code, **self.details}, self.message)
        data["isError"] = True
        return data


def result(data, summary):
    """同时返回给人看的中文摘要和供客户端继续处理的结构化数据。"""
    return {"content": [{"type": "text", "text": summary}], "structuredContent": data}
