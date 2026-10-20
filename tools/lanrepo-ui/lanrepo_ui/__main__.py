"""让 python -m lanrepo_ui 也能跑（开机自启的注册表项会用到）。"""

import sys

from .cli import main

if __name__ == "__main__":
    sys.exit(main())
