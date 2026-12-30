# 用户外部插件目录 (`my_plugins/`)

Lumasync Studio (Rust v3) 支持通过 **JSON 清单 + 外部命令桥接** 添加自定义内容程序，无需重新编译 Rust。

将 `.json` 清单文件放入本目录后，在软件内点击「重扫插件」即可发现并添加到播放列表。

示例见 `../examples/hello_plugin.json` 与 `../examples/hello_plugin.py`。
