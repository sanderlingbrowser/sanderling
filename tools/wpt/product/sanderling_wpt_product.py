"""Lets the runner of the web platform tests start Sanderling. Servo's own classes do the rest,
because the test program speaks the same WebDriver."""

import os
import sys

from wptrunner.browsers import servo
from wptrunner.browsers.base import WebDriverBrowser
from wptrunner.products import Product


class SanderlingBrowser(servo.ServoBrowser):
    init_timeout = 60

    def __init__(self, logger, binary, server_config=None, binary_args=None, **kwargs):
        kwargs.pop("debug_info", None)
        self.hosts_path = servo.write_hosts_file(server_config)
        env = {**os.environ, "RUST_BACKTRACE": "1"}
        # The tests are on this computer.
        for name in list(env):
            if name.lower().endswith("_proxy"):
                del env[name]
        args = [
            "--host-file", self.hosts_path,
            "--certificate-path", server_config.ssl_config["ca_cert_path"],
            *(binary_args or []),
        ]
        kwargs = {key: kwargs[key] for key in ("manager_number",) if key in kwargs}
        WebDriverBrowser.__init__(self, logger, binary=binary, webdriver_binary=binary,
                                  webdriver_args=args, env=env, supports_pac=False, **kwargs)

    def is_alive(self):
        return WebDriverBrowser.is_alive(self)

    def stop(self, force=False):
        # It keeps nothing that would have to be saved.
        return WebDriverBrowser.stop(self, force=True)


def product():
    module = sys.modules[__name__]
    module.__wptrunner__ = {**servo.__wptrunner__, "product": "sanderling",
                            "browser": "SanderlingBrowser"}
    for name in set(servo.__wptrunner__["executor"].values()) | {
        value for value in servo.__wptrunner__.values() if isinstance(value, str)
    }:
        if hasattr(servo, name) and not hasattr(module, name):
            setattr(module, name, getattr(servo, name))
    return Product._from_dunder_wptrunner(module)
