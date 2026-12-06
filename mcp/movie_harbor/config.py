"""先验证本机配置，再允许服务读取网站凭据或用户指定的文件。"""

import json
import os
import re
import stat
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import urlsplit


@dataclass(frozen=True)
class Config:
    """一次启动对应一份不可变配置，repr=False 避免打印配置时显示密钥。"""

    base_url: str
    api_key: str = field(repr=False)
    credential_directory: Path
    allowed_roots: tuple[Path, ...]
    generated_root: Path
    timeout: float


def absolute(value):
    """配置文件里的路径必须从根目录开始，避免受工作目录影响。"""
    if not isinstance(value, str) or not Path(value).is_absolute():
        raise ValueError("配置路径必须是绝对路径")
    return Path(value)


def read_env(path, *, private=False):
    """逐行解析 KEY=VALUE；配置中的内容只作为数据读取。"""
    # 拒绝跟随末级符号链接；非阻塞打开避免遇到管道时一直等待。
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, encoding="utf-8") as stream:
        # 从已经打开的文件取得权限，检查的就是随后要读取的那份文件。
        mode = os.fstat(fd).st_mode
        if not stat.S_ISREG(mode) or (private and stat.S_IMODE(mode) != 0o600):
            raise ValueError("配置必须是普通文件；凭据权限必须为 0600")
        settings = {}
        for line in stream:
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            # 只在第一个等号处分割；值里出现的后续等号属于值本身。
            key, separator, value = line.rstrip("\r\n").partition("=")
            if not separator or not re.fullmatch("[A-Z_][A-Z0-9_]*", key.strip()):
                raise ValueError("配置格式必须为 KEY=VALUE")
            settings[key.strip()] = value
    return settings


def load_config():
    """读取 Compose 挂载的配置，客户端无需提供网站的认证信息。"""
    path = absolute(os.environ.get("MOVIE_HARBOR_MCP_CONFIG"))
    settings = read_env(path)
    raw_url = settings["MOVIE_HARBOR_BASE_URL"]
    url = urlsplit(raw_url)
    # 锁定凭据的接收站点，不允许配置中再嵌入登录名、查询或片段。
    if (url.scheme not in {"http", "https"} or not url.hostname or url.username is not None
            or url.password is not None or url.path not in {"", "/"} or re.search(r"[?#\\\s]", raw_url)):
        raise ValueError("网站地址必须是 HTTP(S) 根地址")
    credentials = absolute(settings["MOVIE_HARBOR_MCP_CREDENTIALS"])
    key = read_env(credentials, private=True).get("MOVIE_HARBOR_MCP_API_KEY", "")
    if not key.startswith("mhmcp_") or len(key) <= 6:
        raise ValueError("网站凭据格式无效")
    # 环境文件中保存的是 JSON 文本，解析后才得到 Python 的目录列表。
    roots = json.loads(settings["MOVIE_HARBOR_MCP_ALLOWED_ROOTS_JSON"])
    if not isinstance(roots, list):
        raise ValueError("文件目录配置必须是数组")
    # 解析出每个已存在目录的真实位置，后续判断文件归属时都用同一套路径。
    roots = tuple(absolute(item).resolve(strict=True) for item in roots)
    if not all(root.is_dir() for root in roots):
        raise ValueError("允许的文件根路径必须是目录")
    generated = absolute(settings.get("MOVIE_HARBOR_MCP_GENERATED_ROOT", str(path.parent / "generated")))
    # 第一次转码才创建末级目录；它的父目录必须已存在。
    generated = generated.parent.resolve(strict=True) / generated.name
    if generated.exists() and not generated.is_dir():
        raise ValueError("转换输出路径必须是目录")
    ms = settings.get("MOVIE_HARBOR_MCP_REQUEST_TIMEOUT_MS", "1800000")
    if not re.fullmatch(r"[0-9]+", ms) or not 0 < int(ms) <= 2**53 - 1:
        raise ValueError("超时必须是正整数毫秒")
    return Config(raw_url.rstrip("/"), key, credentials.resolve().parent,
                  roots, generated.resolve(), int(ms) / 1000)
