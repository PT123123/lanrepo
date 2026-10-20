"""lanrepo-ui — 局域网 F-Droid 仓库的 Web 管理界面 + Windows 托盘图标。

两件事：
1. 一个 HTTP 服务，同时干两活 —— 把 repo/ 目录开放给手机（F-Droid 索引 + APK 下载，
   带 Range 支持），同时在 / 上给出浏览器管理界面。
2. 一个 Windows 托盘图标，常驻管理这个服务：启停、开界面、复制地址、开机自启。
"""

__version__ = "0.1.0"
