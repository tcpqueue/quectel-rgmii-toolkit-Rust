#!/bin/bash

set -u

PACKAGE="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)/simpleadmin"

SYSTEMD_DIRS="/etc/systemd/system /lib/systemd/system"
SIMPLEADMIN_DIR="/usrdata/simpleadmin"
ROOT_BIN="/usrdata/root/bin"
POST_BOOT_FILE="/etc/init.post_boot.sh"
POST_BOOT_BEGIN="# BEGIN SIMPLEADMIN RUST AUTOSTART"
POST_BOOT_END="# END SIMPLEADMIN RUST AUTOSTART"

log() {
    echo "[信息] $*"
}

warn() {
    echo "[警告] $*"
}

remount_rw() {
    trap 'mount -o remount,ro / || echo "[错误] 根目录恢复只读失败" >&2' EXIT
    trap 'exit 1' INT TERM
    mount -o remount,rw / || exit 1
}

remount_ro() {
    sync
    mount -o remount,ro / || exit 1
    trap - EXIT INT TERM
}

stop_service() {
    systemctl stop "$1" >/dev/null 2>&1 || true
    systemctl disable "$1" >/dev/null 2>&1 || true
}

stop_fallback_process() {
    if [ -r "$PACKAGE/runtime_processes.sh" ]; then
        . "$PACKAGE/runtime_processes.sh"
        stop_runtime_kind server
        cleanup_legacy_at_bridges
        return
    fi
    # Older installations do not include the shared process helper.
    # Never trust a stale PID or a process name alone.
    local entry pid birth exe
    for entry in /proc/[0-9]*; do
        pid="${entry##*/}"
        [ "$pid" -gt 1 ] || continue
        birth="$(awk '{print $22}' "$entry/stat" 2>/dev/null)" || continue
        [ -n "$birth" ] || continue
        exe="$(readlink "$entry/exe" 2>/dev/null)" || continue
        [ "$exe" = "$SIMPLEADMIN_DIR/simpleadmin-httpd" ] || continue
        [ "$(awk '{print $22}' "$entry/stat" 2>/dev/null)" = "$birth" ] || continue
        kill "$pid" 2>/dev/null || continue
        sleep 1
        [ "$(readlink "$entry/exe" 2>/dev/null)" = "$exe" ] || continue
        [ "$(awk '{print $22}' "$entry/stat" 2>/dev/null)" = "$birth" ] || continue
        kill -9 "$pid" 2>/dev/null || true
    done
}

remove_post_boot_autostart() {
    [ -f "$POST_BOOT_FILE" ] || return 0
    sed -i "/$POST_BOOT_BEGIN/,/$POST_BOOT_END/d" "$POST_BOOT_FILE" 2>/dev/null || true
    # Remove the old block on upgrade, without creating it again.
    sed -i '/# BEGIN SIMPLEADMIN GO AUTOSTART/,/# END SIMPLEADMIN GO AUTOSTART/d' "$POST_BOOT_FILE" 2>/dev/null || true
}

remove_unit() {
    local unit="$1"
    local dir=""

    stop_service "$unit"
    for dir in $SYSTEMD_DIRS; do
        rm -f "$dir/$unit" "$dir/multi-user.target.wants/$unit" 2>/dev/null || true
    done
}

clear_go_ttl_rules() {
    if [ -f "$PACKAGE/simpleadmin-httpd.armv7" ]; then
        chmod +x "$PACKAGE/simpleadmin-httpd.armv7" || return 1
        SIMPLEADMIN_MANAGE_ROOTFS=0 "$PACKAGE/simpleadmin-httpd.armv7" ttl off >/dev/null 2>&1 || warn "清理 Rust 原生 TTL 规则失败"
    fi
}

remove_simpleadmin_files() {
    log "正在卸载 SimpleAdmin Rust 服务和当前版本文件"
    [ ! -L "$SIMPLEADMIN_DIR" ] || { warn "安装路径异常"; return 1; }
    stop_service simpleadmin-httpd.service
    stop_fallback_process
    clear_go_ttl_rules
    if [ -f "$PACKAGE/web_port.sh" ] && [ ! -L "$SIMPLEADMIN_DIR/http_port" ]; then
        . "$PACKAGE/web_port.sh"
        port="$(simpleadmin_read_http_port "$SIMPLEADMIN_DIR/http_port")" && simpleadmin_firewall remove "$port" || warn "请检查 Web 端口规则"
    fi
    rm -f "$SIMPLEADMIN_DIR/forwarding.json" "$SIMPLEADMIN_DIR/watchdog.json" "$SIMPLEADMIN_DIR/watchdog-state.json" \
        "$SIMPLEADMIN_DIR/freq-lock.json" "$SIMPLEADMIN_DIR/http_port" "$SIMPLEADMIN_DIR/web_port.sh" "$SIMPLEADMIN_DIR/sms-delete-receipts.json"
    remove_post_boot_autostart

    remove_unit simpleadmin-httpd.service
    remove_unit simpleadmin-ota.service
    rm -f "$ROOT_BIN/simplepasswd"
    rm -f "$SIMPLEADMIN_DIR/simpleadmin-httpd"
    rm -f "$SIMPLEADMIN_DIR/simpleadmin.auth"
    rm -f "$SIMPLEADMIN_DIR/server.crt"
    rm -f "$SIMPLEADMIN_DIR/server.key"
    rm -f "$SIMPLEADMIN_DIR/zbims-ca.crt"
    rm -f "$SIMPLEADMIN_DIR/zbims-ca.key"
    rm -f "$SIMPLEADMIN_DIR/at_devices.conf"
    rm -f "$SIMPLEADMIN_DIR/ttlvalue"
    rm -f "$SIMPLEADMIN_DIR/monitor.json"
    rm -f "$SIMPLEADMIN_DIR/cell-lock.json"
    rm -f "$SIMPLEADMIN_DIR/ota-settings.json"
    rm -f /tmp/simpleadmin-httpd.pid
    rm -f "$SIMPLEADMIN_DIR/bridge0_mac"
    rm -f "$SIMPLEADMIN_DIR/mobileap_bridge0_mac.sh"
    rm -f "$SIMPLEADMIN_DIR/socat-armel-static"
    rm -f "$SIMPLEADMIN_DIR/simpleadmin-httpd.pid"
    rm -f "$SIMPLEADMIN_DIR/start_simpleadmin.sh"
    rm -f "$SIMPLEADMIN_DIR/stop_simpleadmin.sh"
    rm -f "$SIMPLEADMIN_DIR/check_web.sh" "$SIMPLEADMIN_DIR/run_simpleadmin.sh"
    rm -f "$SIMPLEADMIN_DIR/runtime_processes.sh"
    rm -f "$SIMPLEADMIN_DIR/prepare_simpleadmin_ports.sh" "$SIMPLEADMIN_DIR/simpleadmin-httpd.new"
    rm -rf "$SIMPLEADMIN_DIR/www.new"
    rm -rf "$SIMPLEADMIN_DIR/www"
    rm -rf "$SIMPLEADMIN_DIR/systemd"

    rmdir "$SIMPLEADMIN_DIR" >/dev/null 2>&1 || true
}

reload_systemd() {
    log "正在重载 systemd 状态"
    systemctl daemon-reload >/dev/null 2>&1 || true
    systemctl reset-failed >/dev/null 2>&1 || true
}

main() {
    log "开始卸载 SimpleAdmin Rust 二进制版本"
    remount_rw
    remove_simpleadmin_files || exit 1
    reload_systemd
    remount_ro
    log "卸载完成"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
