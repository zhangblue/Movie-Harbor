"""本地文件身份、海报头尾检查，以及与旧版兼容的生成文件登记册。"""
import fcntl
import json
import math
import os
import re
import stat
import tempfile
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from .common import ToolError


def identity(info):
    """将操作系统的 stat 结果编码为旧版 JavaScript 登记册使用的格式。"""
    # JS 先把纳秒数转为双精度数，再除以一百万。保持顺序才能匹配旧记录。
    return dict(dev=str(info.st_dev), ino=str(info.st_ino), size=info.st_size,
                mtime_ms=float(info.st_mtime_ns) / 1_000_000)


@dataclass
class CheckedFile:
    """保留用户路径、实际路径和最初身份，避免预检后读取另一个文件。"""
    requested: Path
    real_path: Path
    roots: tuple
    original: os.stat_result
    mime_type: str = ""
    upload_name: str | None = None

    @property
    def size(self):
        """返回最初检查时的字节数，用于容量计算和上传长度声明。"""
        return self.original.st_size

    def matches(self, info):
        """在本进程内用整数纳秒比较，比旧登记册的毫秒值更精确。"""
        return (stat.S_ISREG(info.st_mode) and os.path.samestat(self.original, info)
                and self.size == info.st_size and self.original.st_mtime_ns == info.st_mtime_ns)

    def revalidate(self):
        """重新解析用户原路径，防止软链接改指、文件替换或内容更新。"""
        try:
            current = check_file(self.requested, self.roots)
        except (ToolError, OSError) as exc:
            raise ToolError("file_changed") from exc
        if current.real_path != self.real_path or not self.matches(current.original):
            raise ToolError("file_changed")

    def open(self):
        """打开并复核同一个文件描述符，交给调用方用 with 关闭。"""
        self.revalidate()
        try:
            # O_NONBLOCK 避免路径被换成管道后阻塞，O_NOFOLLOW 拒绝最终组件为链接。
            fd = os.open(self.real_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except OSError as exc:
            raise ToolError("file_changed") from exc
        try:
            if not self.matches(os.fstat(fd)):
                raise ToolError("file_changed")
            return os.fdopen(fd, "rb")
        except BaseException:
            os.close(fd)
            raise


def check_file(path, roots):
    """仅允许读取解析后处于白名单目录下的普通文件。"""
    if not Path(path).is_absolute() or "\0" in str(path):
        raise ToolError("validation_error", "必须使用不含 NUL 的绝对路径")
    try:
        real = Path(path).resolve(strict=True)
        # 配置已把允许目录固定为真实路径；运行时替换目录为软链接不能扩大授权。
        if not any(Path(root).resolve(strict=True) == Path(root) and real.is_relative_to(root) for root in roots):
            raise ToolError("validation_error", "文件不在允许目录内")
        info = real.stat()
    except (OSError, RuntimeError) as exc:
        raise ToolError("file_changed") from exc
    if not stat.S_ISREG(info.st_mode):
        raise ToolError("validation_error", "路径必须指向普通文件")
    return CheckedFile(Path(path), real, tuple(roots), info)


def check_poster(path, roots):
    """读取有限的头尾字节检查图片结构，避免把整张大图片载入内存。"""
    file = check_file(path, roots)
    fmt = {".jpg": "jpeg", ".jpeg": "jpeg", ".png": "png", ".webp": "webp"}.get(file.real_path.suffix.lower())
    if not fmt:
        raise ToolError("validation_error", "海报仅支持 jpg、jpeg、png 或 webp")
    with file.open() as stream:
        head = stream.read(64)
        stream.seek(max(0, file.size - 12))
        tail = stream.read(12)
    file.revalidate()
    if fmt == "jpeg":
        valid = len(head) >= 4 and head.startswith(b"\xff\xd8\xff") and tail.endswith(b"\xff\xd9")
    elif fmt == "png":
        # PNG 首块必须是尺寸非零的 IHDR，末块必须是完整的 IEND。
        valid = (file.size >= 45 and head.startswith(bytes.fromhex("89504e470d0a1a0a0000000d49484452"))
                 and int.from_bytes(head[16:20], "big") > 0 and int.from_bytes(head[20:24], "big") > 0
                 and tail == bytes.fromhex("0000000049454e44ae426082"))
    else:
        # RIFF 长度不含开头的八个字节；第一个图像块不能宣告超出文件的尺寸。
        valid = (len(head) >= 20 and head[:4] == b"RIFF" and int.from_bytes(head[4:8], "little") + 8 == file.size
                 and head[8:12] == b"WEBP" and head[12:16] in (b"VP8 ", b"VP8L", b"VP8X")
                 and 0 < int.from_bytes(head[16:20], "little") <= file.size - 20)
    if not valid:
        raise ToolError("validation_error", "图片内容与扩展名不匹配")
    file.mime_type = "image/" + fmt
    return file, dict(path=str(path), format=fmt, mime_type=file.mime_type, byte_size=file.size,
                      identity=identity(file.original))


def generated_root(config):
    """创建私有输出目录，并验证配置加载时固定的绝对路径未被重定向。"""
    root = Path(config.generated_root)
    if root.parent.resolve(strict=True) / root.name != root:
        raise ToolError("file_changed", "生成目录已经变化，请重新检查配置")
    root.mkdir(mode=0o700, exist_ok=True)
    if root.is_symlink() or not root.is_dir() or root.resolve(strict=True) != root:
        raise ToolError("file_changed", "生成目录已经变化或不是普通目录")
    return root


def valid_identity(value):
    """检查旧版身份字段，拒绝把损坏登记册当作有效的删除授权。"""
    if not isinstance(value, dict):
        return False
    for key in ("dev", "ino"):
        if not isinstance(value.get(key), str) or not re.fullmatch(r"[0-9]+", value[key]):
            return False
    # 原工具用 JavaScript 安全整数记录大小，并只接受有限的毫秒时间戳。
    size = value.get("size")
    mtime = value.get("mtime_ms")
    if type(size) is not int or not 0 <= size <= 2**53 - 1:
        return False
    try:
        return type(mtime) in (float, int) and math.isfinite(mtime)
    except OverflowError:
        return False


@contextmanager
def registry(config):
    """锁住私有目录以串行修改登记册，再通过同目录原子替换保存。"""
    directory = Path(config.credential_directory)
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    # 用目录句柄锁保护整个读改写事务，包括多个 Python 服务进程。
    fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fchmod(fd, 0o700)
        fcntl.flock(fd, fcntl.LOCK_EX)
        path = directory / "generated-files.json"
        try:
            handle = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except FileNotFoundError:
            data = {"version": 1, "files": []}
        except OSError as exc:
            raise ToolError("validation_error", "无法读取生成文件记录") from exc
        else:
            with os.fdopen(handle, "rb") as stream:
                info = os.fstat(handle)
                try:
                    if not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o600:
                        raise ValueError()
                    data = json.load(stream)
                    if type(data["version"]) is not int or data["version"] != 1 or not isinstance(data["files"], list):
                        raise ValueError()
                    for rec in data["files"]:
                        for entry in (rec, rec["source"]):
                            if not isinstance(entry["path"], str) or not valid_identity(entry["identity"]):
                                raise ValueError()
                except (TypeError, KeyError, ValueError) as exc:
                    raise ToolError("validation_error", "生成文件记录损坏或权限不安全") from exc
        yield data["files"]
        # 只有调用方正常退出才保存。临时文件默认仅当前用户可读写。
        with tempfile.NamedTemporaryFile(dir=directory, mode="w", delete=False) as tmp:
            try:
                json.dump(data, tmp, separators=(",", ":"))
                tmp.flush()
                os.fsync(tmp.fileno())
                os.replace(tmp.name, path)
            finally:
                Path(tmp.name).unlink(missing_ok=True)
    finally:
        os.close(fd)


def record_generated(path, source, config):
    """转换后复核来源与输出身份，再授权以后清理这一个具体文件。"""
    with registry(config) as records:
        source.revalidate()
        output = check_file(path, [generated_root(config)])
        if os.path.samestat(source.original, output.original) or str(output.real_path) != str(path):
            raise ToolError("file_changed", "生成文件不能是原视频或路径别名")
        with output.open() as stream:
            os.fchmod(stream.fileno(), 0o600)
        output.revalidate()
        if any(r["path"] == str(path) for r in records):
            raise ToolError("validation_error", "生成文件已经登记")
        records.append(dict(path=str(path), identity=identity(output.original),
                            source=dict(path=str(source.real_path), identity=identity(source.original))))
    return output


def delete_generated(path, config):
    """仅删除登记路径和当前身份同时匹配的生成文件。"""
    with registry(config) as records:
        rec = next((r for r in records if r["path"] == str(path)), None)
        if rec is None:
            raise ToolError("validation_error", "不是 MCP 生成文件")
        file = check_file(path, [generated_root(config)])
        if str(file.real_path) != rec["path"] or identity(file.original) != rec["identity"]:
            raise ToolError("file_changed", "生成文件身份已经变化，拒绝删除")
        file.revalidate()
        file.real_path.unlink()
        records.remove(rec)
