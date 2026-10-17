"""`apksigner.exe` shim.

Android's build-tools ship `apksigner.bat`, which fdroidserver cannot use: its
discovery only stats the extensionless name, and it spawns subprocesses without
a shell, so a .bat never executes. This shim is installed as a genuine console
script (.exe) and just forwards to the jar that the .bat wraps.
"""

import os
import shutil
import subprocess
import sys


def _find_jar():
    explicit = os.environ.get("APKSIGNER_JAR")
    if explicit:
        return explicit
    sdk = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT") or ""
    build_tools = os.path.join(sdk, "build-tools")
    if os.path.isdir(build_tools):
        for version in sorted(os.listdir(build_tools), reverse=True):
            jar = os.path.join(build_tools, version, "lib", "apksigner.jar")
            if os.path.isfile(jar):
                return jar
    raise SystemExit("apksigner-shim: no apksigner.jar found (set APKSIGNER_JAR)")


def main():
    java = shutil.which("java") or "java"
    return subprocess.call([java, "-jar", _find_jar(), *sys.argv[1:]])
