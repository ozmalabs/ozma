# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from pathlib import Path

from setuptools import find_namespace_packages, setup
from setuptools.command.build_py import build_py


class BuildController(build_py):
    def run(self):
        super().run()
        # Runtime paths in the flat controller layout are relative to main.py.
        self.copy_file("ota_signing.pub", str(Path(self.build_lib) / "ota_signing.pub"))


setup(
    py_modules=sorted(path.stem for path in Path(".").glob("*.py") if path.stem != "setup"),
    packages=find_namespace_packages(exclude=("tests", "tests.*", "build", "build.*", "dist")),
    package_data={"": ["*.css", "*.html", "*.js", "*.json", "*.png", "*.svg", "*.webp", "*.yaml", "*.yml", "*.conf", "*.woff2"]},
    cmdclass={"build_py": BuildController},
)
