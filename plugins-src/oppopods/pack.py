"""把编译好的 OPPO 耳机插件 exe 与 package/ 目录打包为内置插件 zip。"""
import pathlib
import zipfile

root = pathlib.Path(__file__).resolve().parent
repo = root.parent.parent
exe = repo / "target" / "release" / "zephin-plugin-oppopods.exe"
out = repo / "assets" / "plugins" / "oppopods-0.1.1.zip"
out.parent.mkdir(parents=True, exist_ok=True)
pkg = root / "package"
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for path in sorted(pkg.rglob("*")):
        if path.is_file():
            z.write(path, path.relative_to(pkg).as_posix())
    z.write(exe, "plugin.exe")
print(out, out.stat().st_size)
