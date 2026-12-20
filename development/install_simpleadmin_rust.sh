#!/bin/bash

set -Eeuo pipefail

PKG_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
SIMPLEADMIN_SRC="$PKG_DIR/simpleadmin"

SIMPLEADMIN_DIR="/usrdata/simpleadmin"
TTL_VALUE_FILE="$SIMPLEADMIN_DIR/ttlvalue"
AT_DEVICES_FILE="$SIMPLEADMIN_DIR/at_devices.conf"
SYSTEMD_UNIT="simpleadmin-httpd.service"
OTA_UNIT="simpleadmin-ota.service"
SYSTEMD_DIR=""
WANTS_DIR=""
SERVICE_UNIT_INSTALLED="0"
FALLBACK_PID_FILE="/tmp/simpleadmin-httpd.pid"
FALLBACK_START_SCRIPT="$SIMPLEADMIN_DIR/start_simpleadmin.sh"
FALLBACK_STOP_SCRIPT="$SIMPLEADMIN_DIR/stop_simpleadmin.sh"
PORT_PREPARE_SCRIPT="$SIMPLEADMIN_DIR/prepare_simpleadmin_ports.sh"
POST_BOOT_FILE="/etc/init.post_boot.sh"
POST_BOOT_LOG_FILE="/dev/null"
REBOOT_MARKER_FILE="/tmp/simpleadmin-reboot-required"
INSTALL_RESULT_FILE="/tmp/simpleadmin-install-result.env"
POST_BOOT_BEGIN="# BEGIN SIMPLEADMIN RUST AUTOSTART"
POST_BOOT_END="# END SIMPLEADMIN RUST AUTOSTART"
ROOT_BIN="/usrdata/root/bin"
MOBILEAP_HELPER_SRC="$SIMPLEADMIN_SRC/mobileap_bridge0_mac.sh"
MOBILEAP_HELPER_SCRIPT="$SIMPLEADMIN_DIR/mobileap_bridge0_mac.sh"
MOBILEAP_RESULT_FILE="/dev/null"
MOBILEAP_CFG_TOUCHED="0"
HTTP_PORT=80

log() {
    echo "[信息] $*"
}

warn() {
    echo "[警告] $*"
}

write_install_result() {
    local status="$1" msg="$2" tmp
    tmp="$(mktemp "$INSTALL_RESULT_FILE.XXXXXX")" || return 1
    {
        echo "INSTALL_STATUS=$status"
        echo "REBOOT_REQUIRED=0"
        if [ -n "$msg" ]; then echo "INSTALL_ERROR=$msg"; fi
    } > "$tmp" && [ ! -d "$INSTALL_RESULT_FILE" ] && mv -f "$tmp" "$INSTALL_RESULT_FILE" || {
        rm -f "$tmp"
        return 1
    }
}

write_install_failure_result() {
    write_install_result FAIL "$1" || true
}

write_install_success_result() {
    write_install_result OK ""
}

fail() {
    write_install_failure_result "$*"
    echo "[错误] $*" >&2
    exit 1
}

trap 'fail "安装命令失败（第 $LINENO 行），请查看诊断报告"' ERR

preflight() {
    [ "$(id -u)" = "0" ] || fail "ADB shell 不是 root，无法安装"
    [ ! -L "$PKG_DIR/install-credentials.json" ] || fail "安装凭据路径异常"
    require_file "$PKG_DIR/SHA256SUMS"
    require_file "$SIMPLEADMIN_SRC/www/index.html"
    require_file "$SIMPLEADMIN_SRC/www/login.html"
    (cd "$PKG_DIR" && sha256sum -c SHA256SUMS) || fail "安装包校验失败，请重新完整解压并上传"
    chmod +x "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7"
    "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7" --version || fail "程序不能在此固件执行（架构、内核或执行权限不兼容）"
    if [ -f "$PKG_DIR/install-credentials.json" ]; then
        SIMPLEADMIN_MANAGE_ROOTFS=0 "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7" install-credentials --check < "$PKG_DIR/install-credentials.json" || fail "账号密码配置无效；原服务未停止"
    fi
    [ ! -L "$SIMPLEADMIN_DIR" ] && [ ! -L "$SIMPLEADMIN_DIR/simpleadmin.auth" ] && [ ! -L "$SIMPLEADMIN_DIR/http_port" ] || fail "安装路径异常"
    require_web_credentials
    local needed available
    needed="$(du -sk "$SIMPLEADMIN_SRC" | awk '{print $1}')"
    available="$(df -Pk /usrdata | awk 'END {print $4}')"
    case "$needed:$available" in *[!0-9:]*|:*|*:) fail "无法检查 /usrdata 剩余空间" ;; esac
    [ "$available" -gt "$((needed + 2048))" ] || fail "/usrdata 空间不足，需要安装包大小加 2 MiB 余量"
    . "$SIMPLEADMIN_SRC/web_port.sh"
    if [ "${SIMPLEADMIN_HTTP_PORT+x}" = x ]; then
        HTTP_PORT="$SIMPLEADMIN_HTTP_PORT"
        simpleadmin_valid_port "$HTTP_PORT" || fail "HTTP 端口必须是 1–65535 的整数"
    else
        HTTP_PORT="$(simpleadmin_read_http_port "$SIMPLEADMIN_DIR/http_port")" || fail "无法读取已有 HTTP 端口"
    fi
    local previous_port port_hex occupied
    previous_port="$(simpleadmin_read_http_port "$SIMPLEADMIN_DIR/http_port" 2>/dev/null || true)"
    if [ "$previous_port" != "$HTTP_PORT" ]; then
        port_hex="$(printf '%04X' "$HTTP_PORT")"
        occupied="$(awk -v suffix=":$port_hex" 'FNR > 1 && substr($2,length($2)-4) == suffix && $4 == "0A" {print $10}' /proc/net/tcp /proc/net/tcp6 2>/dev/null || true)"
        [ -z "$occupied" ] || fail "HTTP 端口 $HTTP_PORT 已被占用，请选择其他端口；原服务未停止"
    fi
    log "管理页面 HTTP 端口：$HTTP_PORT"
}

install_http_port() {
    local file="$SIMPLEADMIN_DIR/http_port"
    if [ -f "$file" ] && [ "$(cat "$file")" = "$HTTP_PORT" ]; then
        return 0
    fi
    rm -f "$file.new"
    printf '%s\n' "$HTTP_PORT" > "$file.new"
    chmod 644 "$file.new"
    mv -f "$file.new" "$file"
}

wait_for_web() {
    local attempt=0
    while [ "$attempt" -lt 10 ]; do
        attempt=$((attempt + 1))
        if bash "$SIMPLEADMIN_DIR/check_web.sh" >/dev/null 2>&1; then
            sleep 1
            bash "$SIMPLEADMIN_DIR/check_web.sh" >/dev/null 2>&1 && return 0
        fi
        sleep 1
    done
    bash "$SIMPLEADMIN_DIR/check_web.sh" || true
    return 1
}

ROOT_RW=0
PREVIOUS=""
RESTORE=0
PREVIOUS_PORT=""
PREVIOUS_SYSTEMD=0
# Copy small runtime files, but do not duplicate the old binary or site on flash.
backup_runtime() {
    [ -f "$SIMPLEADMIN_DIR/simpleadmin-httpd" ] || return 0
    PREVIOUS="$(mktemp -d "$SIMPLEADMIN_DIR/.previous.XXXXXX")"
    if systemctl is-enabled "$SYSTEMD_UNIT" >/dev/null 2>&1; then PREVIOUS_SYSTEMD=1; fi
    local name
    for name in check_web.sh run_simpleadmin.sh web_port.sh prepare_simpleadmin_ports.sh runtime_processes.sh start_simpleadmin.sh stop_simpleadmin.sh mobileap_bridge0_mac.sh systemd http_port; do
        if [ -e "$SIMPLEADMIN_DIR/$name" ]; then cp -a "$SIMPLEADMIN_DIR/$name" "$PREVIOUS/"; fi
    done
    if [ -f "$POST_BOOT_FILE" ]; then cp -p "$POST_BOOT_FILE" "$PREVIOUS/post_boot"; fi
    PREVIOUS_PORT="$(simpleadmin_read_http_port "$SIMPLEADMIN_DIR/http_port" 2>/dev/null || true)"
    ln "$SIMPLEADMIN_DIR/simpleadmin-httpd" "$PREVIOUS/simpleadmin-httpd"
    chmod 755 "$PREVIOUS/simpleadmin-httpd"
    sync
    RESTORE=1
}

restore_runtime() {
    local name had_fallback=0
    if [ -x "$PREVIOUS/start_simpleadmin.sh" ]; then had_fallback=1; fi
    warn "启动验证未通过，正在恢复上一版"
    stop_existing_simpleadmin_runtime
    if [ -n "$PREVIOUS_PORT" ] && [ "$PREVIOUS_PORT" != "$HTTP_PORT" ]; then
        simpleadmin_firewall remove "$HTTP_PORT" || warn "新端口规则清理失败"
    fi
    for name in check_web.sh run_simpleadmin.sh web_port.sh prepare_simpleadmin_ports.sh runtime_processes.sh start_simpleadmin.sh stop_simpleadmin.sh mobileap_bridge0_mac.sh systemd; do
        if [ ! -e "$PREVIOUS/$name" ]; then rm -rf "$SIMPLEADMIN_DIR/$name" || return 1; fi
    done
    for name in "$PREVIOUS"/*; do
        case "$name" in
            */post_boot) cp -p "$name" "$POST_BOOT_FILE" || return 1 ;;
            */systemd|*/www)
                rm -rf "$SIMPLEADMIN_DIR/${name##*/}" || return 1
                mv "$name" "$SIMPLEADMIN_DIR/" || return 1 ;;
            *) if [ ! "$name" -ef "$SIMPLEADMIN_DIR/${name##*/}" ]; then
                    mv -f "$name" "$SIMPLEADMIN_DIR/" || return 1
                fi ;;
        esac
    done
    if [ "$PREVIOUS_PORT" = 80 ]; then printf '80\n' > "$SIMPLEADMIN_DIR/http_port"; fi
    sync
    if [ -n "$SYSTEMD_DIR" ] && [ -f "$SIMPLEADMIN_DIR/systemd/$SYSTEMD_UNIT" ]; then
        atomic_copy "$SIMPLEADMIN_DIR/systemd/$SYSTEMD_UNIT" "$SYSTEMD_DIR/$SYSTEMD_UNIT" 644 || return 1
        if [ -f "$SIMPLEADMIN_DIR/systemd/$OTA_UNIT" ]; then
            atomic_copy "$SIMPLEADMIN_DIR/systemd/$OTA_UNIT" "$SYSTEMD_DIR/$OTA_UNIT" 644 || return 1
        fi
        systemctl daemon-reload || return 1
    fi
    if [ "$PREVIOUS_SYSTEMD" = 1 ]; then
        systemctl enable "$SYSTEMD_UNIT" && systemctl restart "$SYSTEMD_UNIT" || return 1
    elif [ "$had_fallback" = 1 ]; then
        "$FALLBACK_START_SCRIPT" || return 1
    else
        return 0
    fi
    wait_for_web
}

finish_install() {
    local rc="$1"
    trap - ERR EXIT INT TERM
    set +e
    rm -f "$PKG_DIR/install-credentials.json"
    if [ "$RESTORE" = 1 ]; then
        if restore_runtime; then rm -rf "$PREVIOUS"; else warn "恢复未完成，保留备份 $PREVIOUS"; fi
    fi
    if [ "$ROOT_RW" = 1 ]; then
        sync
        mount -o remount,ro / || warn "根目录恢复只读失败"
    fi
    exit "$rc"
}

atomic_copy() {
    local src="$1" dst="$2" mode="$3" staging
    staging="$(mktemp "$dst.XXXXXX")" || return 1
    cp "$src" "$staging" && chmod "$mode" "$staging" && mv -f "$staging" "$dst" || { rm -f "$staging"; return 1; }
}

remount_rw() {
    trap 'finish_install "$?"' EXIT
    ROOT_RW=1
    trap 'exit 1' INT TERM
    mount -o remount,rw / || fail "根目录切换为读写失败"
}

remount_ro() {
    sync
    mount -o remount,ro / || fail "根目录恢复只读失败"
    ROOT_RW=0
    trap - EXIT INT TERM
}

require_file() {
    [ -f "$1" ] || fail "缺少文件: $1"
}

is_valid_auth_file() {
    local file="$1"
    local line=""

    [ -s "$file" ] || return 1
    line="$(grep -v '^[[:space:]]*#' "$file" 2>/dev/null | grep -v '^[[:space:]]*$' | head -n 1 || true)"
    case "$line" in
        *:*)
            [ -n "${line%%:*}" ] || return 1
            [ -n "${line#*:}" ] || return 1
            return 0
            ;;
    esac
    return 1
}

# Never install a built-in password. Existing credentials are preserved.
require_web_credentials() {
    if ! is_valid_auth_file "$SIMPLEADMIN_DIR/simpleadmin.auth"; then
        if [ ! -f "$PKG_DIR/install-credentials.json" ] ||
           ! "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7" install-credentials --check --require-web < "$PKG_DIR/install-credentials.json"; then
            fail "首次安装或认证文件缺失，请在安装器中勾选设置 Web 账号和密码"
        fi
    fi
}

is_writable_dir() {
    local dir="$1"
    [ -d "$dir" ] || mkdir -p "$dir" 2>/dev/null || return 1
    [ -w "$dir" ]
}

find_systemd_dir() {
    local dir="/lib/systemd/system"

    if is_writable_dir "$dir"; then
        echo "$dir"
        return 0
    fi

    return 1
}

remove_unit_files_from_dir() {
    local dir="$1"
    local unit="$2"

    [ -n "$dir" ] || return 0
    rm -f "$dir/$unit" "$dir/multi-user.target.wants/$unit" 2>/dev/null || true
}

remove_systemd_unit_files() {
    remove_unit_files_from_dir /etc/systemd/system "$SYSTEMD_UNIT"
    remove_unit_files_from_dir /lib/systemd/system "$SYSTEMD_UNIT"
}

remove_stale_etc_unit() {
    remove_unit_files_from_dir /etc/systemd/system "$SYSTEMD_UNIT"
}

link_unit() {
    local unit="$1"

    [ -n "$SYSTEMD_DIR" ] || return 1
    [ -n "$WANTS_DIR" ] || return 1
    mkdir -p "$WANTS_DIR" 2>/dev/null || return 1
    ln -sf "$SYSTEMD_DIR/$unit" "$WANTS_DIR/$unit"
}

remove_post_boot_autostart() {
    [ -f "$POST_BOOT_FILE" ] || return 0
    sed -i "/$POST_BOOT_BEGIN/,/$POST_BOOT_END/d" "$POST_BOOT_FILE" 2>/dev/null || true
    # Remove the old block on upgrade, without creating it again.
    sed -i '/# BEGIN SIMPLEADMIN GO AUTOSTART/,/# END SIMPLEADMIN GO AUTOSTART/d' "$POST_BOOT_FILE" 2>/dev/null || true
}

install_post_boot_autostart() {
    local parent=""

    parent="$(dirname "$POST_BOOT_FILE")"
    if [ ! -d "$parent" ] || [ ! -w "$parent" ]; then
        warn "post_boot 目录不可写，未安装自启动: $parent"
        return 1
    fi

    if [ ! -f "$POST_BOOT_FILE" ]; then
        warn "未找到 post_boot 脚本，跳过自启动安装: $POST_BOOT_FILE"
        return 1
    fi

    if [ ! -w "$POST_BOOT_FILE" ]; then
        warn "post_boot 脚本不可写，未安装自启动: $POST_BOOT_FILE"
        return 1
    fi

    remove_post_boot_autostart
    cat >> "$POST_BOOT_FILE" <<EOF
$POST_BOOT_BEGIN
(
    sleep 3
    if [ -x "$FALLBACK_START_SCRIPT" ]; then
        "$FALLBACK_START_SCRIPT" >> "$POST_BOOT_LOG_FILE" 2>&1
    fi
) &
$POST_BOOT_END
EOF
    [ "$?" = 0 ] || return 1
    chmod +x "$POST_BOOT_FILE" 2>/dev/null || true
    log "post_boot 自启动已安装: $POST_BOOT_FILE"
}

install_at_device_config() {
    mkdir -p "$SIMPLEADMIN_DIR"
    log "正在写入 AT 设备配置：直接使用 /dev/smd11"
    cat > "$AT_DEVICES_FILE" <<'EOF'
/dev/smd11
EOF
    chmod 0644 "$AT_DEVICES_FILE"
}

stop_existing_simpleadmin_runtime() {
    log "正在停止旧的 SimpleAdmin 运行实例"
    log "正在请求 systemd 停止应用服务"
    systemctl stop "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
    log "正在停用旧服务自启动"
    systemctl disable "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
    # Never execute an old stop script or trust its stale PID file.
    . "$SIMPLEADMIN_SRC/runtime_processes.sh"
    log "正在按可执行文件路径核对残留进程"
    stop_runtime_kind server
    cleanup_legacy_at_bridges
    rm -f "$FALLBACK_PID_FILE"
    log "旧应用进程清理完成"
    # Keep a valid but disabled unit available for recovery.
    systemctl daemon-reload >/dev/null 2>&1 || true
    systemctl reset-failed >/dev/null 2>&1 || true
}

install_ttl_state() {
    log "正在初始化 Rust 原生 TTL 配置"
    local ttl_value="0"

    if [ -f "$TTL_VALUE_FILE" ]; then
        ttl_value="$(grep -o "[0-9]\{1,3\}" "$TTL_VALUE_FILE" 2>/dev/null | head -n 1 || true)"
    fi

    case "$ttl_value" in
        ""|*[!0-9]*) ttl_value="0" ;;
    esac
    if [ "$ttl_value" -gt 255 ]; then
        ttl_value="0"
    fi

    mkdir -p "$SIMPLEADMIN_DIR"
    echo "$ttl_value" > "$TTL_VALUE_FILE"
    chmod 0644 "$TTL_VALUE_FILE"
}

install_mobileap_helper_script() {
    require_file "$MOBILEAP_HELPER_SRC"
    atomic_copy "$MOBILEAP_HELPER_SRC" "$MOBILEAP_HELPER_SCRIPT" 755
}

maybe_install_bridge0_mac_config() {
    if [ ! -x "$MOBILEAP_HELPER_SCRIPT" ]; then
        warn "mobileap bridge0 MAC 辅助脚本缺失或不可执行: $MOBILEAP_HELPER_SCRIPT"
        return 0
    fi

    SIMPLEADMIN_DIR="$SIMPLEADMIN_DIR" \
    MOBILEAP_RESULT_FILE="$MOBILEAP_RESULT_FILE" \
    SIMPLEADMIN_FIX_BRIDGE0_MAC="${SIMPLEADMIN_FIX_BRIDGE0_MAC:-1}" \
    "$MOBILEAP_HELPER_SCRIPT" || warn "mobileap bridge0 MAC 辅助脚本执行失败"

    # The current helper never requires a reboot. Do not evaluate its output.
}

install_simpleadmin_files() {
    log "正在安装 SimpleAdmin Rust 运行文件"
    require_file "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7"
    require_file "$SIMPLEADMIN_SRC/systemd/simpleadmin-httpd.service"
    require_file "$SIMPLEADMIN_SRC/simplepasswd"
    require_file "$MOBILEAP_HELPER_SRC"

    mkdir -p "$SIMPLEADMIN_DIR" "$ROOT_BIN"
    [ "$(stat -c %u "$SIMPLEADMIN_DIR")" = "$EUID" ] || fail "安装目录所有者异常"
    chmod 755 "$SIMPLEADMIN_DIR"
    # No files from an older world-writable installation may redirect writes.
    for entry in "$SIMPLEADMIN_DIR"/*; do
        [ ! -L "$entry" ] || fail "安装目录存在符号链接，请先检查"
        [ -e "$entry" ] || continue
        [ "$(stat -c %u "$entry")" = "$EUID" ] || fail "安装目录文件属主异常"
        if [ -f "$entry" ]; then
            [ "$(stat -c %h "$entry")" = 1 ] || fail "安装目录存在硬链接，请先检查"
            chmod go-w "$entry"
        fi
    done
    mkdir -p "$SIMPLEADMIN_DIR/www"
    rm -f "$SIMPLEADMIN_DIR/simpleadmin-httpd.new"
    # Finish and verify both copies before stopping the installed service.
    rm -rf "$SIMPLEADMIN_DIR/www.new"
    cp -f "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7" "$SIMPLEADMIN_DIR/simpleadmin-httpd.new"
    cp -r "$SIMPLEADMIN_SRC/www" "$SIMPLEADMIN_DIR/www.new"
    cmp "$SIMPLEADMIN_SRC/simpleadmin-httpd.armv7" "$SIMPLEADMIN_DIR/simpleadmin-httpd.new"
    (cd "$SIMPLEADMIN_DIR/www.new" && sed -n 's#  simpleadmin/www/#  #p' "$PKG_DIR/SHA256SUMS" | sha256sum -c -)
    sync
    backup_runtime
    stop_existing_simpleadmin_runtime
    if [ "$RESTORE" = 1 ]; then
        mv "$SIMPLEADMIN_DIR/www" "$PREVIOUS/www"
    else
        rm -rf "$SIMPLEADMIN_DIR/www"
    fi
    rm -rf "$SIMPLEADMIN_DIR/console" "$SIMPLEADMIN_DIR/systemd"
    mkdir -p "$SIMPLEADMIN_DIR/systemd"

    mv -f "$SIMPLEADMIN_DIR/simpleadmin-httpd.new" "$SIMPLEADMIN_DIR/simpleadmin-httpd"
    chmod 755 "$SIMPLEADMIN_DIR" "$SIMPLEADMIN_DIR/simpleadmin-httpd"

    mv "$SIMPLEADMIN_DIR/www.new" "$SIMPLEADMIN_DIR/www"
    for entry in check_web.sh run_simpleadmin.sh web_port.sh; do
        atomic_copy "$SIMPLEADMIN_SRC/$entry" "$SIMPLEADMIN_DIR/$entry" 755
    done
    chmod 755 "$SIMPLEADMIN_DIR/check_web.sh" "$SIMPLEADMIN_DIR/run_simpleadmin.sh"
    install_http_port

    atomic_copy "$SIMPLEADMIN_SRC/simplepasswd" "$ROOT_BIN/simplepasswd" 755

    install_mobileap_helper_script

    if [ -f "$SIMPLEADMIN_DIR/simpleadmin.auth" ]; then chmod 600 "$SIMPLEADMIN_DIR/simpleadmin.auth"; fi

    cp -f "$SIMPLEADMIN_SRC/systemd/$SYSTEMD_UNIT" "$SIMPLEADMIN_DIR/systemd/$SYSTEMD_UNIT"
    cp -f "$SIMPLEADMIN_SRC/systemd/$OTA_UNIT" "$SIMPLEADMIN_DIR/systemd/$OTA_UNIT"
    chmod 644 "$SIMPLEADMIN_DIR/systemd/"*.service
    install_fallback_scripts
    install_systemd_unit || warn "systemd 服务无法安装到 /lib/systemd/system；如果服务无法启动，将使用 post_boot 兜底"
}

install_fallback_scripts() {
    atomic_copy "$SIMPLEADMIN_SRC/runtime_processes.sh" "$SIMPLEADMIN_DIR/runtime_processes.sh" 755
    local script
    cat > "$PORT_PREPARE_SCRIPT.new" <<'EOF'
#!/bin/sh
. /usrdata/simpleadmin/runtime_processes.sh
. /usrdata/simpleadmin/web_port.sh
HTTP_PORT="$(simpleadmin_read_http_port)" || exit 1
PORT_HEX="$(printf '%04X' "$HTTP_PORT")"

open_web_port() {
    simpleadmin_open_web "$HTTP_PORT"
}

web_listener_inodes() {
    awk -v suffix=":$PORT_HEX" 'FNR > 1 && substr($2,length($2)-4) == suffix && $4 == "0A" {print $10}' /proc/net/tcp /proc/net/tcp6 2>/dev/null | sort -u
}
web_owner_pids() {
    for inode in $(web_listener_inodes); do
        for fd in /proc/[0-9]*/fd/*; do
            [ "$(readlink "$fd" 2>/dev/null)" = "socket:[$inode]" ] || continue
            pid="${fd#/proc/}"; echo "${pid%%/*}"
        done
    done | sort -u
}
stop_known_web_conflicts() {
    for pid in $(web_owner_pids); do
        if [ "$(runtime_kind "$pid")" = server ]; then
            stop_runtime_kind server
        elif [ "$(readlink "/proc/$pid/exe" 2>/dev/null)" = /usr/sbin/lighttpd ] ||
             [ "$(readlink "/proc/$pid/exe" 2>/dev/null)" = /usr/bin/lighttpd ]; then
            if tr '\000' '\n' < "/proc/$pid/cmdline" | grep -qx /data/lighttpd.conf; then
                kill "$pid" 2>/dev/null || true
            fi
        fi
    done
}
describe_web_owners() {
    for pid in $(web_owner_pids); do
        echo "pid=$pid executable=$(readlink "/proc/$pid/exe" 2>/dev/null)"
    done
}
wait_for_web_port_free() {
    for attempt in 1 2 3 4 5; do
        [ -z "$(web_listener_inodes)" ] && return 0
        stop_known_web_conflicts
        sleep 1
    done
    [ -z "$(web_listener_inodes)" ] && return 0
    echo "[错误] $HTTP_PORT 端口仍被占用，SimpleAdmin Rust 无法绑定 :$HTTP_PORT" >&2
    describe_web_owners >&2
    return 1
}
open_web_port || exit 1
stop_known_web_conflicts
wait_for_web_port_free
EOF
    cat > "$FALLBACK_START_SCRIPT.new" <<'EOF'
#!/bin/sh
SIMPLEADMIN_DIR=/usrdata/simpleadmin
. "$SIMPLEADMIN_DIR/runtime_processes.sh"
if [ -n "$(runtime_pids server)" ]; then
    bash "$SIMPLEADMIN_DIR/check_web.sh"
    exit "$?"
fi
"$SIMPLEADMIN_DIR/prepare_simpleadmin_ports.sh" || exit 1
cleanup_legacy_at_bridges
nohup "$SIMPLEADMIN_DIR/run_simpleadmin.sh" >/dev/null 2>&1 < /dev/null &
sleep 2
bash "$SIMPLEADMIN_DIR/check_web.sh"
EOF
    cat > "$FALLBACK_STOP_SCRIPT.new" <<'EOF'
#!/bin/sh
. /usrdata/simpleadmin/runtime_processes.sh
stop_runtime_kind server
cleanup_legacy_at_bridges
rm -f /tmp/simpleadmin-httpd.pid
EOF
    for script in "$FALLBACK_START_SCRIPT" "$FALLBACK_STOP_SCRIPT" "$PORT_PREPARE_SCRIPT"; do
        chmod 755 "$script.new"
        mv -f "$script.new" "$script"
    done
}

install_systemd_unit() {
    SYSTEMD_DIR="$(find_systemd_dir || true)"
    [ -n "$SYSTEMD_DIR" ] || return 1
    WANTS_DIR="$SYSTEMD_DIR/multi-user.target.wants"

    mkdir -p "$WANTS_DIR" 2>/dev/null || return 1
    remove_stale_etc_unit
    atomic_copy "$SIMPLEADMIN_DIR/systemd/$SYSTEMD_UNIT" "$SYSTEMD_DIR/$SYSTEMD_UNIT" 644 || return 1
    # Started on demand for online updates, never at boot.
    atomic_copy "$SIMPLEADMIN_DIR/systemd/$OTA_UNIT" "$SYSTEMD_DIR/$OTA_UNIT" 644 || warn "在线更新服务单元安装失败，在线更新将不可用"
    link_unit "$SYSTEMD_UNIT" || return 1
    SERVICE_UNIT_INSTALLED="1"
    log "systemd 服务已安装: $SYSTEMD_DIR/$SYSTEMD_UNIT"
    return 0
}

start_fallback_service() {
    log "正在使用 /usrdata 后台模式启动 SimpleAdmin Rust"
    "$FALLBACK_STOP_SCRIPT" >/dev/null 2>&1 || true
    local log_file
    log_file="$(mktemp /tmp/simpleadmin-fallback-start.XXXXXX)" || fail "后台启动日志创建失败"
    if "$FALLBACK_START_SCRIPT" >"$log_file" 2>&1; then
        rm -f "$log_file"
        log "后台进程启动完成"
    else
        if grep -Eq "端口已被占用|端口仍被占用|port .* is already in use" "$log_file" 2>/dev/null; then
            warn "$HTTP_PORT 端口已被占用，SimpleAdmin Rust 无法绑定 :$HTTP_PORT"
            cat "$log_file" 2>/dev/null || true
            rm -f "$log_file"
            fail "请在安装器中选择空闲端口，或先停止占用 $HTTP_PORT 端口的服务"
        fi
        mv -f "$log_file" /tmp/simpleadmin-fallback-start.out || true
        warn "后台启动失败，详情请查看 /tmp/simpleadmin-fallback-start.out"
        fail "simpleadmin-httpd 后台启动失败"
    fi
}

restart_services() {
    if [ "$SERVICE_UNIT_INSTALLED" = "1" ] && command -v systemctl >/dev/null 2>&1; then
        log "正在重载 systemd 并启动 SimpleAdmin Rust 服务（AT 调试关闭）"
        systemctl daemon-reload >/dev/null 2>&1 || true
        systemctl enable "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
        systemctl restart "$SYSTEMD_UNIT" >/dev/null 2>&1 || warn "服务启动失败或当前设备不支持: $SYSTEMD_UNIT"
        if wait_for_web && systemctl is-active "$SYSTEMD_UNIT" >/dev/null 2>&1; then
            echo "[成功] $SYSTEMD_UNIT 已启动"
            remove_post_boot_autostart
            return 0
        fi
        warn "$SYSTEMD_UNIT 未处于 active 状态，改用 post_boot 自启动"
    fi

    if [ "$SERVICE_UNIT_INSTALLED" != "1" ]; then
        warn "systemd 服务未安装到 /lib/systemd/system，改用 post_boot 自启动"
    fi
    systemctl stop "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
    systemctl disable "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
    # Keep the unit available until the fallback passes its health check.
    systemctl daemon-reload >/dev/null 2>&1 || true
    install_post_boot_autostart || fail "无法安装开机自启动，请检查固件的 systemd/post_boot 支持"
    start_fallback_service
    log "正在检查服务启动状态:"
    if wait_for_web; then
        echo "[成功] simpleadmin-httpd 进程已运行"
    else
        fail "simpleadmin-httpd 启动失败"
    fi
}

reset_install_runtime_markers() {
    rm -f "$REBOOT_MARKER_FILE" "$INSTALL_RESULT_FILE" 2>/dev/null || true
}

write_reboot_marker_if_mobileap_cfg_touched() {
    rm -f "$REBOOT_MARKER_FILE" "$INSTALL_RESULT_FILE" 2>/dev/null || true
    # Persisting the live bridge MAC needs no runtime network changes.
}

main() {
    [ -d "$SIMPLEADMIN_SRC" ] || fail "安装包不完整: $SIMPLEADMIN_SRC"
    log "开始安装 SimpleAdmin Rust 和 Rust 原生 SMD AT 服务"
    trap 'finish_install "$?"' EXIT
    reset_install_runtime_markers
    preflight
    remount_rw
    install_simpleadmin_files
    install_at_device_config
    install_ttl_state
    if [ -f "$PKG_DIR/install-credentials.json" ]; then
        SIMPLEADMIN_MANAGE_ROOTFS=0 "$SIMPLEADMIN_DIR/simpleadmin-httpd" install-credentials < "$PKG_DIR/install-credentials.json" || fail "保存账号密码失败"
        rm -f "$PKG_DIR/install-credentials.json"
        log "所选账号密码已保存"
    fi
    is_valid_auth_file "$SIMPLEADMIN_DIR/simpleadmin.auth" || fail "未能建立 Web 认证文件"
    maybe_install_bridge0_mac_config
    sync
    restart_services
    RESTORE=0
    if [ -n "$PREVIOUS_PORT" ] && [ "$PREVIOUS_PORT" != "$HTTP_PORT" ]; then
        simpleadmin_firewall remove "$PREVIOUS_PORT" || warn "旧管理端口规则清理失败"
    fi
    if [ -n "$PREVIOUS" ]; then rm -rf "$PREVIOUS"; fi
    remount_ro
    write_reboot_marker_if_mobileap_cfg_touched
    write_install_success_result
    log "安装完成。账号密码按本次选择保存；未选择修改的密码保持不变"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
