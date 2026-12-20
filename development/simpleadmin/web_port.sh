#!/bin/sh

# Read data only; never execute a configuration file as shell code.
simpleadmin_valid_port() {
    case "$1" in ''|0*|*[!0-9]*) return 1 ;; esac
    [ "${#1}" -le 5 ] && [ "$1" -le 65535 ]
}

simpleadmin_read_http_port() (
    file="${1:-/usrdata/simpleadmin/http_port}"
    port=80
    if [ -e "$file" ]; then
        port="$(cat "$file")" || return 1
    fi
    if ! simpleadmin_valid_port "$port"; then
        echo "[错误] HTTP 端口配置无效，请在安装器中指定 1–65535 的端口重新安装" >&2
        return 1
    fi
    printf '%s\n' "$port"
)

# One port-scoped chain shared by boot and live port changes. Populate the entire
# chain before attaching it. A later rmnet interface cannot inherit LAN access.
simpleadmin_firewall() (
    action="$1"; port="$2"
    simpleadmin_valid_port "$port" || exit 1
    chain="SA_WEB_$port"
    command -v iptables >/dev/null 2>&1 || exit 1
    if [ "$action" = remove ]; then
        if iptables -C INPUT -p tcp --dport "$port" -j "$chain" 2>/dev/null; then
            iptables -D INPUT -p tcp --dport "$port" -j "$chain" || exit 1
        fi
        if iptables -S "$chain" >/dev/null 2>&1; then
            iptables -F "$chain" && iptables -X "$chain" || exit 1
        fi
        exit 0
    fi
    [ "$action" = install ] || exit 1
    if iptables -C INPUT -p tcp --dport "$port" -j "$chain" 2>/dev/null; then
        # Never flush a live chain. Refuse to start if it is incomplete.
        iptables -C "$chain" -j DROP || exit 1
        exit 0
    fi
    iptables -N "$chain" 2>/dev/null || exit 1
    trap 'iptables -F "$chain" 2>/dev/null && iptables -X "$chain" 2>/dev/null || true' EXIT
    for lan in lo bridge0 br0 br-lan eth0 usb+ rndis+ ecm+; do
        iptables -A "$chain" -i "$lan" -j ACCEPT || exit 1
    done
    iptables -A "$chain" -j DROP || exit 1
    iptables -I INPUT 1 -p tcp --dport "$port" -j "$chain" || exit 1
    trap - EXIT
)
simpleadmin_open_web() (
    for delay in 1 1 2; do
        simpleadmin_firewall install "$1" && exit 0
        sleep "$delay"
    done
    echo "[错误] 无法为管理端口 $1 设置接口访问限制" >&2
    exit 1
)
