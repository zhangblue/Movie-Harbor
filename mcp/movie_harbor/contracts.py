"""读取并检查对外接口说明；所有工具和上传前的容量检查复用相同的规则。"""

import json
import re
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker, ValidationError, validators

from .common import ToolError

# 和源文件放在一起的工具目录可以在没有网络、没有后端数据库的情况下读取。
_schema_ref = "screen-info.schema.json"
_screen_info_schema = json.loads(Path(__file__).with_name(_schema_ref).read_text(encoding="utf-8"))


def _inline_screen_info(value):
    """发送工具清单前内联本地共享契约，客户端无需另行解析外部文件。"""
    if isinstance(value, list):
        return [_inline_screen_info(item) for item in value]
    if isinstance(value, dict):
        if value == {"$ref": _schema_ref}:
            return _screen_info_schema
        return {key: _inline_screen_info(item) for key, item in value.items()}
    return value


CATALOG = _inline_screen_info(json.loads(Path(__file__).with_name("tools.json").read_text(encoding="utf-8")))
INSTRUCTIONS = Path(__file__).with_name("instructions.txt").read_text(encoding="utf-8").strip()


def _pattern(validator, pattern, value, schema):
    """让 Python 的正则检查与现有客户端看到的 JavaScript 正则语义一致。"""
    if not isinstance(value, str):
        return
    # JavaScript 的数字类只识别 ASCII；UUID 仍兼容小写、大写字母。
    pattern = pattern.replace("[0-9a-f]", "[0-9a-fA-F]")
    if pattern.endswith("$"):
        # Python 的 $ 也能匹配末尾换行之前的位置，这里要匹配真正的结尾。
        pattern = pattern[:-1] + r"\Z"
    if not re.search(pattern, value, flags=re.ASCII):
        yield ValidationError("字符串格式不符")


# 只定制正则关键字，其他 JSON Schema 校验继续使用库里的实现。
ContractValidator = validators.extend(Draft202012Validator, {"pattern": _pattern})


def _validators(key):
    """启动时创建校验器，后续调用复用；不改动客户端看到的原始契约。"""
    validators = {}
    for spec in CATALOG:
        validators[spec["name"]] = ContractValidator(spec[key], format_checker=FormatChecker())
    return validators


_inputs = _validators("inputSchema")
_outputs = _validators("outputSchema")


def _normalize_numbers(value):
    """JSON 把 1 和 1.0 都视为整数；进入 Python 业务函数前统一成 int。"""
    if isinstance(value, float) and value.is_integer():
        return int(value)
    # 一个请求可以包含嵌套的对象或数组，因此也要逐项处理其中的数字。
    if isinstance(value, dict):
        return {key: _normalize_numbers(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_normalize_numbers(item) for item in value]
    return value


def validate_input(name, args):
    """写入之前拒绝错误参数，避免在错误信息中回显用户提供的字段。"""
    if not _inputs[name].is_valid(args):
        raise ToolError("validation_error", "参数无效，请按工具声明提供参数。")
    return _normalize_numbers(args)


def validate_output(name, data):
    """后端的结果也要符合契约，防止额外的内部字段被返回给客户端。"""
    if not _outputs[name].is_valid(data):
        raise ToolError("invalid_response")
    return data
