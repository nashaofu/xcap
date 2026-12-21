#!/bin/sh
set -eu

systemctl --user disable --now xcap-bridge.service
