"""支持 Codex 从任意工作目录用虚拟环境中的 Python 启动本目录。"""

import asyncio

from movie_harbor.server import main


if __name__ == "__main__":
    # 安装脚本注册 --stdio，参数处理与 python -m movie_harbor.server 共用。
    asyncio.run(main())
