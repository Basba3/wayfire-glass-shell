#!/usr/bin/env python3
import os, sys, subprocess

print("=== Checking built binaries and configs ===")
assert os.path.exists("/home/klew/wayfire-glass-shell/plugin/build/libliquid-glass.so"), "Plugin .so missing!"
assert os.path.exists("/home/klew/wayfire-glass-shell/shell/target/release/wayfire-glass-shell"), "Shell release binary missing!"
assert os.path.exists("/home/klew/wayfire-glass-shell/screenshot.sh"), "screenshot.sh missing!"
assert os.path.exists("/home/klew/wayfire-glass-shell/fn-actions.sh"), "fn-actions.sh missing!"
assert os.path.exists(os.path.expanduser("~/.config/wayfire.ini")), "wayfire.ini missing!"

print("All components verified successfully.")
