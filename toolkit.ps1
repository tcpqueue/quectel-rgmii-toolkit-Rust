param([switch]$DiagnoseOnly, [switch]$OpenWebOnly, [string]$HttpPort = '', [switch]$CredentialsFromStdin)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
$OutputEncoding = [Console]::OutputEncoding
$adb = Join-Path $PSScriptRoot 'adb.exe'
$development = Join-Path $PSScriptRoot 'development'
$serial = $null
$deviceChecked = $false
$stagingStarted = $false
$exitCode = 1
$logDir = Join-Path $PSScriptRoot 'logs'
if ($env:SIMPLEADMIN_REPORT_DIR) { $logDir = $env:SIMPLEADMIN_REPORT_DIR }
try { New-Item -ItemType Directory -Force -Path $logDir | Out-Null }
catch { $logDir = $env:TEMP }
$report = Join-Path $logDir ('simpleadmin-{0}-{1}.txt' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $PID)

function Event([string]$Kind, [string]$Value) {
    Write-Output ('@@SIMPLEADMIN|' + $Kind + '|' + $Value)
}

function Log([string]$Message) {
    [Console]::WriteLine($Message)
    [Console]::Out.Flush()
    Add-Content -LiteralPath $report -Value $Message -Encoding UTF8
}

function AdbCommand([string[]]$Arguments, [switch]$Quiet) {
    if ($serial) { $Arguments = @('-s', $serial) + $Arguments }
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $adb
    # Quote each Windows argument separately, including trailing backslashes.
    $info.Arguments = ($Arguments | ForEach-Object {
        '"' + (($_ -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
    }) -join ' '
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $info.StandardErrorEncoding = [Text.Encoding]::UTF8
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $info
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $limit = if ($Arguments -contains 'push' -or ($Arguments -match 'install_simpleadmin_rust.sh')) { 900000 } else { 60000 }
    $started = $false
    try {
        $started = $process.Start()
        $streams = foreach ($reader in @($process.StandardOutput, $process.StandardError)) {
            $buffer = New-Object 'char[]' 4096
            [pscustomobject]@{
                Reader = $reader
                Buffer = $buffer
                Task = $reader.ReadAsync($buffer, 0, $buffer.Length)
                Partial = ''
            }
        }
        $lines = New-Object 'System.Collections.Generic.List[string]'
        $remaining = 524288
        while ($true) {
            if ($timer.ElapsedMilliseconds -ge $limit) { throw 'ADB 操作超时，请检查设备连接。' }
            $active = $false
            $progress = $false
            foreach ($stream in $streams) {
                if ($null -eq $stream.Task) { continue }
                $active = $true
                if (-not $stream.Task.IsCompleted) { continue }
                $progress = $true
                $n = $stream.Task.GetAwaiter().GetResult()
                $parts = ($stream.Partial + [string]::new($stream.Buffer, 0, $n)) -split '\r?\n'
                $stream.Task = $null
                $count = $parts.Length
                if ($n -gt 0) {
                    $stream.Task = $stream.Reader.ReadAsync($stream.Buffer, 0, $stream.Buffer.Length)
                    $stream.Partial = ''
                    if ($parts[-1].Length -lt 16384) {
                        $stream.Partial = $parts[-1]
                        $count--
                    }
                }
                for ($i = 0; $i -lt $count; $i++) {
                    $line = $parts[$i]
                    if ($line.Length -eq 0) { continue }
                    if ($remaining -lt $line.Length -or $lines.Count -ge 16384) { throw 'ADB 返回数据过多，操作已停止。' }
                    $remaining -= $line.Length
                    if (-not $Quiet) { Log $line }
                    $lines.Add($line)
                }
            }
            if (-not $active -and $process.HasExited) { break }
            if (-not $progress) { Start-Sleep -Milliseconds 25 }
        }
        [pscustomobject]@{ Code = $process.ExitCode; Lines = $lines.ToArray() }
    } finally {
        if ($started -and -not $process.HasExited) {
            $process.Kill()
            $null = $process.WaitForExit(2000)
        }
        $process.Dispose()
    }
}

function RequireAdb([string[]]$Arguments) {
    $result = AdbCommand $Arguments
    if ($result.Code -ne 0) { throw "ADB command failed: $($Arguments[0]) (exit $($result.Code))" }
}

function CheckDevice {
    Log '正在检查所选设备的系统、模块特征、权限及临时目录（只读检查）。'
    $probe = @'
echo SIMPLEADMIN_PREFLIGHT=1
echo SA_SYSTEM=$(uname -s)
echo SA_ARCH=$(uname -m)
echo SA_UID=$(id -u)
if [ -d /usrdata ] && { [ -c /dev/smd11 ] || [ -f /usrdata/etc/data/mobileap_cfg.xml ] || [ -f /etc/data/mobileap_cfg.xml ]; }; then echo SA_MODULE=1; else echo SA_MODULE=0; fi
if command -v bash >/dev/null 2>&1; then echo SA_BASH=1; else echo SA_BASH=0; fi
if [ -d /tmp ] && [ -w /tmp ]; then echo SA_TMP=1; else echo SA_TMP=0; fi
echo SIMPLEADMIN_PREFLIGHT_DONE=1
'@
    $probe = $probe.Replace("`r", '')
    $result = AdbCommand @('shell', $probe)
    $lines = @($result.Lines | ForEach-Object { $_.Trim() })
    if ($result.Code -ne 0 -or $lines -notcontains 'SIMPLEADMIN_PREFLIGHT_DONE=1') {
        throw '无法读取所选设备的系统信息，请检查 ADB 连接并重新选择模块。'
    }
    if ($lines -notcontains 'SA_SYSTEM=Linux' -or $lines -notcontains 'SA_ARCH=armv7l' -or $lines -notcontains 'SA_MODULE=1') {
        throw '所选 ADB 设备未通过模块兼容性检查。请连接 Quectel 模块，排除手机、模拟器或其他 ADB 设备；若通过端口转发连接，请确认转发目标是模块本身。'
    }
    if (-not $OpenWebOnly) {
        if ($lines -notcontains 'SA_UID=0') { throw '当前 ADB 没有 root 权限，无法安装或诊断模块。请使用模块提供的 root ADB 连接。' }
        if ($lines -notcontains 'SA_BASH=1') { throw '模块固件缺少 Bash，当前安装器无法在此固件上运行。' }
        if ($lines -notcontains 'SA_TMP=1') { throw '模块的 /tmp 不存在或不可写，尚未上传任何文件。请检查固件的临时目录挂载状态；根目录只读本身是正常的，不要直接解除根目录只读来绕过此检查。' }
    }
}

function WriteInstallCredentials([string]$Json) {
    if ($serial -match '["\r\n]') { throw 'ADB 设备序列号格式无效。' }
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $adb
    $quotedSerial = $serial -replace '(\\+)$', '$1$1'
    $info.Arguments = '-s "' + $quotedSerial + '" exec-in sh -c "umask 077; set -C; cat > /tmp/development/install-credentials.json"'
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $info
    try {
        $null = $process.Start()
        $stdout = $process.StandardOutput.BaseStream.CopyToAsync([IO.Stream]::Null)
        $stderr = $process.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
        $bytes = [Text.Encoding]::UTF8.GetBytes($Json)
        $process.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
        $process.StandardInput.Close()
        if (-not $process.WaitForExit(15000)) { $process.Kill(); throw '安装凭据传输超时，尚未安装。' }
        if ($process.ExitCode -ne 0) { throw '安装凭据传输失败，尚未安装。' }
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $expectedHash = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant() }
        finally { $sha.Dispose() }
        $verified = $false
        for ($attempt = 0; $attempt -lt 10; $attempt++) {
            $digest = AdbCommand @('shell', 'sha256sum /tmp/development/install-credentials.json') -Quiet
            if ($digest.Code -eq 0 -and ($digest.Lines -join ' ').Trim().StartsWith($expectedHash + ' ')) { $verified = $true; break }
            Start-Sleep -Milliseconds 100
        }
        if (-not $verified) { throw '安装凭据完整性校验失败，尚未安装。' }
        Log '账号密码已传入模块临时内存并校验；不写入命令行和日志。'
    } finally { $process.Dispose() }
}
function ReadHttpPort {
    $probe = 'if [ -e /usrdata/simpleadmin/http_port ]; then cat /usrdata/simpleadmin/http_port; else echo 80; fi'
    $result = AdbCommand @('shell', $probe) -Quiet
    $value = ($result.Lines -join "`n").Trim()
    if ($result.Code -ne 0 -or $value -cnotmatch '^[1-9][0-9]{0,4}$' -or [int]$value -gt 65535) {
        throw '无法读取模块的 HTTP 端口配置，请在安装器中勾选修改端口后重新安装。'
    }
    Log "Device HTTP port: $value"
    return $value
}

function ProbeWeb([switch]$KeepTunnel) {
    $devicePort = ReadHttpPort
    Event 'http-port' $devicePort
    $forward = AdbCommand @('forward', 'tcp:0', "tcp:$devicePort") -Quiet
    $port = ($forward.Lines | Where-Object { $_ -match '^\d+$' } | Select-Object -Last 1)
    if ($forward.Code -ne 0 -or -not $port) { throw 'Unable to create an ADB HTTP tunnel.' }
    $success = $false
    try {
        foreach ($page in @(@('/', 'SimpleAdminSpaMode'), @('/login.html', 'loginLanguage'), @('/js/locales.js', 'root.Lang'))) {
            $request = [System.Net.HttpWebRequest]::Create("http://127.0.0.1:$port$($page[0])")
            $request.Proxy = $null
            $request.Timeout = 5000
            $request.ReadWriteTimeout = 5000
            $request.AllowAutoRedirect = $false
            $response = $request.GetResponse()
            try {
                if ($page[0] -eq '/' -and [int]$response.StatusCode -eq 303 -and $response.Headers['Location'] -eq '/login.html') { continue }
                $reader = New-Object System.IO.StreamReader($response.GetResponseStream())
                try { $body = $reader.ReadToEnd() } finally { $reader.Dispose() }
                if ([int]$response.StatusCode -ne 200 -or -not $body.Contains($page[1])) {
                    throw "Unexpected HTTP response for $($page[0])."
                }
            } finally { $response.Dispose() }
        }
        Log 'PC_HTTP_CHECK=OK (ADB tunnel; LAN reachability must be checked separately)'
        $success = $true
        if ($KeepTunnel) {
            Log "Open on this PC: http://127.0.0.1:$port/ (available while ADB is connected)"
            Event 'url' "http://127.0.0.1:$port/"
        }
    } finally {
        if (-not $KeepTunnel -or -not $success) {
            $null = AdbCommand @('forward', '--remove', "tcp:$port") -Quiet
        }
    }
}

function Diagnose {
    Log 'Collecting diagnostics. No login, SMS, AT commands or configuration changes.'
    $source = Join-Path $development 'diagnose_simpleadmin.sh'
    $remote = "/tmp/simpleadmin-diagnose-$PID.sh"
    try {
        RequireAdb @('push', $source, $remote)
        RequireAdb @('shell', "bash $remote")
    } finally {
        $null = AdbCommand @('shell', "rm -f $remote") -Quiet
    }
}

try {
    $credentialJson = $null
    if ($CredentialsFromStdin) {
        if ($DiagnoseOnly -or $OpenWebOnly) { throw '仅安装模式支持设置账号密码。' }
        $buffer = New-Object char[] 4097
        $length = [Console]::In.ReadBlock($buffer, 0, $buffer.Length)
        if ($length -gt 4096 -or $length -eq 0) { throw '安装凭据为空或超过长度限制。' }
        $credentialJson = -join $buffer[0..($length-1)]
        try { $credentialObject = ConvertFrom-Json -InputObject $credentialJson -ErrorAction Stop }
        catch { throw '安装凭据格式无效。' }
        $allowed = @('web_username','web_password','root_password')
        if ($null -eq $credentialObject -or $credentialObject -is [Array] -or $credentialObject -is [string]) { throw '安装凭据格式无效。' }
        foreach ($property in $credentialObject.PSObject.Properties) {
            if ($property.Name -notin $allowed -or $property.Value -isnot [string]) { throw '安装凭据字段无效。' }
        }
    }
    Event 'report' $report
    Event 'stage' 'device'
    if ($HttpPort -ne '' -and ($HttpPort -cnotmatch '^[1-9][0-9]{0,4}$' -or [int]$HttpPort -gt 65535)) {
        throw 'HTTP 端口必须是 1–65535 的整数。'
    }
    Log ('SimpleAdmin {0} - {1}' -f $(if ($DiagnoseOnly) { 'diagnostics' } else { 'installer' }), (Get-Date -Format o))
    if (-not (Test-Path -LiteralPath $adb)) { throw 'adb.exe is missing. Extract the entire offline ZIP first.' }
    $devices = AdbCommand @('devices')
    if ($devices.Code -ne 0) { throw 'ADB device enumeration failed.' }
    $ready = @($devices.Lines | Where-Object { $_ -match '^\S+\s+device$' } | ForEach-Object { ($_ -split '\s+')[0] })
    if ($env:ANDROID_SERIAL) {
        if ($ready -notcontains $env:ANDROID_SERIAL) { throw 'ANDROID_SERIAL is not a connected, authorized device.' }
        $serial = $env:ANDROID_SERIAL
    } elseif ($ready.Count -eq 1) {
        $serial = $ready[0]
    } else { throw 'Connect exactly one authorized ADB device, or set ANDROID_SERIAL to select one.' }
    Log "Selected device: $serial"
    CheckDevice
    $deviceChecked = $true
    if ($OpenWebOnly) {
        Event 'stage' 'verify'
        ProbeWeb -KeepTunnel
        $exitCode = 0
    } elseif ($DiagnoseOnly) {
        Event 'stage' 'diagnose'
        Diagnose
        Event 'stage' 'verify'
        ProbeWeb
        $exitCode = 0
    } else {
        if (-not (Test-Path (Join-Path $development 'SHA256SUMS'))) { throw 'Package checksums are missing. Extract the entire offline ZIP.' }
        Event 'stage' 'upload'
        $stagingStarted = $true
        RequireAdb @('shell', 'rm -rf /tmp/development; rm -f /tmp/simpleadmin-install-result.env')
        RequireAdb @('push', $development, '/tmp/development')
        RequireAdb @('shell', 'test ! -L /tmp/development && test $(stat -c %u /tmp/development) = 0 && chmod 700 /tmp/development')
        if ($credentialJson) { WriteInstallCredentials $credentialJson }
        Event 'stage' 'install'
        $installCommand = 'bash /tmp/development/install_simpleadmin_rust.sh'
        if ($HttpPort -ne '') { $installCommand = "SIMPLEADMIN_HTTP_PORT=$HttpPort $installCommand" }
        $install = AdbCommand @('shell', $installCommand)
        $result = AdbCommand @('shell', 'cat /tmp/simpleadmin-install-result.env')
        if ($install.Code -ne 0 -or $result.Code -ne 0 -or $result.Lines -notcontains 'INSTALL_STATUS=OK') {
            throw 'Installation did not pass. See the error and diagnostics in this report.'
        }
        Event 'stage' 'verify'
        ProbeWeb -KeepTunnel
        $null = AdbCommand @('shell', 'ip -4 addr show')
        Log 'Installation and HTTP checks passed. Use http:// with a reachable module IPv4 address and the device HTTP port shown above.'
        if ($result.Lines -contains 'REBOOT_REQUIRED=1') {
            Log 'Network configuration changed. Restart the module manually, then check its current IP address.'
            Event 'reboot' 'required'
        }
        $exitCode = 0
    }
} catch {
    Log "ERROR: $($_.Exception.Message)"
    Event 'error' ($_.Exception.Message -replace '[\r\n]+', ' ')
    Event 'failure' 'operation'
    if ($deviceChecked -and $serial -and -not $DiagnoseOnly -and -not $OpenWebOnly) {
        if ($stagingStarted) {
            try { $null = AdbCommand @('shell', 'rm -f /tmp/development/install-credentials.json') -Quiet } catch {}
        }
        try { Diagnose } catch { Log "Diagnostics incomplete: $($_.Exception.Message)" }
    }
} finally {
    if ($stagingStarted -and $serial -and -not $DiagnoseOnly -and -not $OpenWebOnly) {
        $null = AdbCommand @('shell', 'rm -rf /tmp/development') -Quiet
    }
    $credentialJson = $null; $credentialObject = $null
    Log "Report saved: $report"
    Event 'result' ([string]$exitCode)
}
exit $exitCode
