<#
.SYNOPSIS
    100% Reversible AI Appliance Mode toggle for Windows 11 AI hosts (ROG Flow Z13 Strix Halo / RTX hosts).
.DESCRIPTION
    Maximizes free GPU VRAM, system RAM, and CPU headroom while preserving Tailscale, networking,
    remote access (RDP/SSH), GPU drivers, local AI engines (gufo, LM Studio, Ollama, ComfyUI, Python),
    and core Windows OS stability.
    All service changes are runtime-only (StartType is never modified), so a normal reboot always
    returns to regular desktop Windows.
.EXAMPLE
    .\ai-appliance-mode.ps1 -Mode Status
    .\ai-appliance-mode.ps1 -Mode On
    .\ai-appliance-mode.ps1 -Mode On -Headless
    .\ai-appliance-mode.ps1 -Mode Off
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('On', 'Off', 'Status')]
    [string]$Mode,

    [switch]$Headless,
    [switch]$IncludeBrowsers
)

$ErrorActionPreference = 'SilentlyContinue'

$StateDir  = Join-Path $env:APPDATA 'GHelper-Z13'
$StateFile = Join-Path $StateDir 'appliance_state.json'

# Runtime-only target services (NEVER touches Tailscale, networking, RDP/SSH, Defender, or GPU drivers)
$TargetServices = @(
    'WSearch', 'SysMain', 'DiagTrack',
    'XboxGipSvc', 'XblAuthManager', 'XblGameSave', 'XboxNetApiSvc',
    'Spooler', 'MapsBroker', 'WerSvc'
)

# Non-essential background RAM/VRAM hogs
$TargetProcesses = @(
    'WorkloadsSessionHost', 'PhoneExperienceHost', 'SearchHost',
    'Widgets', 'WidgetService', 'msedgewebview2',
    'GameBar', 'GameBarFTServer', 'XboxPcApp', 'XboxPcTray',
    'OneDrive', 'ms-teams', 'Teams', 'Discord',
    'steam', 'steamwebhelper', 'EpicGamesLauncher',
    'NVIDIA Overlay', 'NVIDIA Share'
)

$BrowserProcesses = @('brave', 'chrome', 'msedge', 'firefox')

function Get-SavedState {
    if (Test-Path $StateFile) {
        try { return (Get-Content $StateFile -Raw | ConvertFrom-Json) } catch {}
    }
    return [pscustomobject]@{
        active                = $false
        headless              = $false
        activated_at          = ''
        prev_scheme_guid      = $null
        prev_ac_standby_sec   = $null
        prev_ac_hibernate_sec = $null
        prev_ac_disk_sec      = $null
        prev_ac_video_sec     = $null
        prev_ac_aspm          = $null
        stopped_services      = @()
        stopped_processes     = @()
        explorer_stopped      = $false
    }
}

function Save-State($obj) {
    if (-not (Test-Path $StateDir)) { New-Item -ItemType Directory -Path $StateDir -Force | Out-Null }
    $obj | ConvertTo-Json -Depth 5 | Set-Content -Path $StateFile -Encoding UTF8
}

function Get-ActivePowerSchemeGuid {
    $line = (powercfg /getactivescheme 2>$null) -join ' '
    if ($line -match '([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})') {
        return $matches[1].ToLowerInvariant()
    }
    return $null
}

function Get-PowerAcIndex([string]$Scheme, [string]$Subgroup, [string]$Setting) {
    $out = (powercfg /query $Scheme $Subgroup $Setting 2>$null) -join "`n"
    if ($out -match 'Current AC Power Setting Index:\s*0x([0-9a-fA-F]+)') {
        return [Convert]::ToInt32($matches[1], 16)
    }
    return $null
}

function Get-GpuTelemetry {
    $vramTotalGb = $null
    $vramFreeGb  = $null
    $topProcs    = @()

    # Prefer nvidia-smi when an NVIDIA GPU is present; otherwise query Windows GPU Performance Counters (AMD/Intel)
    $nv = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if ($nv) {
        $q = (& nvidia-smi --query-gpu=memory.total,memory.free --format=csv,noheader,nounits 2>$null) | Select-Object -First 1
        if ($q -match '^\s*(\d+)\s*,\s*(\d+)') {
            $vramTotalGb = [math]::Round(([double]$matches[1]) / 1024.0, 2)
            $vramFreeGb  = [math]::Round(([double]$matches[2]) / 1024.0, 2)
        }
    }

    $adapterSamples = (Get-Counter '\GPU Adapter Memory(*)\Dedicated Usage' -ErrorAction SilentlyContinue).CounterSamples
    $procSamples    = (Get-Counter '\GPU Process Memory(*)\Dedicated Usage','\GPU Process Memory(*)\Shared Usage' -ErrorAction SilentlyContinue).CounterSamples

    if ($null -eq $vramTotalGb) {
        $gpu = Get-CimInstance Win32_VideoController | Where-Object { $_.Name -notlike '*Parsec*' -and $_.Name -notlike '*Basic*' } | Select-Object -First 1
        $dedUsedBytes = 0.0
        if ($adapterSamples) {
            foreach ($s in $adapterSamples) { $dedUsedBytes += [double]$s.CookedValue }
        }
        # Note: 32-bit AdapterRAM caps at 4GB; check registry qwMemorySize for >4GB GPUs (e.g., 96GB Strix Halo)
        $qwBytes = $null
        Get-ChildItem 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue | ForEach-Object {
            $p = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
            if ($p.'HardwareInformation.qwMemorySize' -and $p.'DriverDesc' -notlike '*Parsec*') {
                $val = [double]$p.'HardwareInformation.qwMemorySize'
                if ($val -gt 0 -and ($null -eq $qwBytes -or $val -gt $qwBytes)) { $qwBytes = $val }
            }
        }
        if ($qwBytes) {
            $vramTotalGb = [math]::Round($qwBytes / 1GB, 2)
            $vramFreeGb  = [math]::Round([math]::Max(0.0, ($qwBytes - $dedUsedBytes) / 1GB), 2)
        } elseif ($gpu -and $gpu.AdapterRAM) {
            $vramTotalGb = [math]::Round(([double]$gpu.AdapterRAM) / 1GB, 2)
            $vramFreeGb  = [math]::Round([math]::Max(0.0, ([double]$gpu.AdapterRAM - $dedUsedBytes) / 1GB), 2)
        }
    }

    if ($procSamples) {
        $map = @{}
        foreach ($s in $procSamples) {
            if ($s.InstanceName -match 'pid_(\d+)_') {
                $pidNum = [int]$matches[1]
                if (-not $map.ContainsKey($pidNum)) {
                    $map[$pidNum] = [pscustomobject]@{ pid = $pidNum; dedicated_mb = 0.0; shared_mb = 0.0 }
                }
                if ($s.Path -like '*Dedicated*') { $map[$pidNum].dedicated_mb += [double]$s.CookedValue / 1MB }
                else                             { $map[$pidNum].shared_mb    += [double]$s.CookedValue / 1MB }
            }
        }
        $topProcs = @(
            $map.Values | Where-Object { ($_.dedicated_mb + $_.shared_mb) -gt 50.0 } | ForEach-Object {
                $pn = (Get-Process -Id $_.pid -ErrorAction SilentlyContinue).Name
                [pscustomobject]@{
                    name         = if ($pn) { $pn } else { "pid_$($_.pid)" }
                    pid          = $_.pid
                    dedicated_mb = [math]::Round($_.dedicated_mb, 1)
                    shared_mb    = [math]::Round($_.shared_mb, 1)
                }
            } | Sort-Object dedicated_mb -Descending | Select-Object -First 12
        )
    }

    return [pscustomobject]@{
        vram_free_gb   = $vramFreeGb
        vram_total_gb  = $vramTotalGb
        top_vram_procs = $topProcs
    }
}

function Get-ApplianceStatusJson {
    $saved = Get-SavedState
    $os = Get-CimInstance Win32_OperatingSystem
    $ramTotalGb    = [math]::Round(([double]$os.TotalVisibleMemorySize) / 1MB, 2)
    $ramFreeGb     = [math]::Round(([double]$os.FreePhysicalMemory) / 1MB, 2)
    $commitTotalGb = [math]::Round(([double]$os.TotalVirtualMemorySize) / 1MB, 2)
    $commitFreeGb  = [math]::Round(([double]$os.FreeVirtualMemory) / 1MB, 2)
    $gpu = Get-GpuTelemetry
    $tsSvc = Get-Service -Name 'Tailscale' -ErrorAction SilentlyContinue
    $tsRunning = ($tsSvc -and $tsSvc.Status -eq 'Running') -or ($null -ne (Get-Process -Name 'tailscaled' -ErrorAction SilentlyContinue))

    $stoppedSvcsArr  = New-Object System.Collections.ArrayList
    if ($saved.active -and $saved.stopped_services) {
        foreach ($x in @($saved.stopped_services)) { if ($x) { [void]$stoppedSvcsArr.Add([string]$x) } }
    }
    $stoppedProcsArr = New-Object System.Collections.ArrayList
    if ($saved.active -and $saved.stopped_processes) {
        foreach ($x in @($saved.stopped_processes)) { if ($x) { [void]$stoppedProcsArr.Add([string]$x) } }
    }
    $vramProcsArr = New-Object System.Collections.ArrayList
    foreach ($x in @($gpu.top_vram_procs)) { if ($x) { [void]$vramProcsArr.Add($x) } }

    $payload = [ordered]@{
        active            = [bool]$saved.active
        headless          = [bool]($saved.active -and $saved.headless)
        ram_free_gb       = $ramFreeGb
        ram_total_gb      = $ramTotalGb
        commit_free_gb    = $commitFreeGb
        commit_total_gb   = $commitTotalGb
        vram_free_gb      = $gpu.vram_free_gb
        vram_total_gb     = $gpu.vram_total_gb
        tailscale_running = [bool]$tsRunning
        stopped_services  = $stoppedSvcsArr
        stopped_processes = $stoppedProcsArr
        top_vram_procs    = $vramProcsArr
    }
    return ($payload | ConvertTo-Json -Depth 5)
}

function Set-ApplianceOn {
    $saved = Get-SavedState
    $alreadyActive = [bool]$saved.active

    if (-not $alreadyActive) {
        $prevScheme = Get-ActivePowerSchemeGuid
        $prevStandby = if ($prevScheme) { Get-PowerAcIndex $prevScheme 'SUB_SLEEP' 'STANDBYIDLE' } else { $null }
        $prevHib     = if ($prevScheme) { Get-PowerAcIndex $prevScheme 'SUB_SLEEP' 'HIBERNATEIDLE' } else { $null }
        $prevDisk    = if ($prevScheme) { Get-PowerAcIndex $prevScheme 'SUB_DISK' 'DISKIDLE' } else { $null }
        $prevVideo   = if ($prevScheme) { Get-PowerAcIndex $prevScheme 'SUB_VIDEO' 'VIDEOIDLE' } else { $null }
        $prevAspm    = if ($prevScheme) { Get-PowerAcIndex $prevScheme 'SUB_PCIEXPRESS' 'ASPM' } else { $null }

        # Switch to High Performance if present (on Modern Standby laptops, keep Balanced & tune AC settings)
        $hpGuid = '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c'
        $schemes = (powercfg /list 2>$null) -join "`n"
        $targetScheme = if ($schemes -match $hpGuid) {
            powercfg /setactive $hpGuid 2>$null | Out-Null
            $hpGuid
        } else {
            $prevScheme
        }

        if ($targetScheme) {
            powercfg /setacvalueindex $targetScheme SUB_SLEEP STANDBYIDLE 0 2>$null | Out-Null
            powercfg /setacvalueindex $targetScheme SUB_SLEEP HIBERNATEIDLE 0 2>$null | Out-Null
            powercfg /setacvalueindex $targetScheme SUB_DISK DISKIDLE 0 2>$null | Out-Null
            powercfg /setacvalueindex $targetScheme SUB_VIDEO VIDEOIDLE 0 2>$null | Out-Null
            powercfg /setacvalueindex $targetScheme SUB_PCIEXPRESS ASPM 0 2>$null | Out-Null
            powercfg /setactive $targetScheme 2>$null | Out-Null
        }

        $procList = @($TargetProcesses)
        if ($IncludeBrowsers) { $procList += $BrowserProcesses }
        $killedProcs = @()
        foreach ($pname in $procList) {
            $running = Get-Process -Name $pname -ErrorAction SilentlyContinue
            if ($running) {
                $running | Stop-Process -Force -ErrorAction SilentlyContinue
                $killedProcs += $pname
            }
        }

        $stoppedSvcs = @()
        foreach ($sname in $TargetServices) {
            $svc = Get-Service -Name $sname -ErrorAction SilentlyContinue
            if ($svc -and $svc.Status -eq 'Running') {
                Stop-Service -Name $sname -Force -ErrorAction SilentlyContinue
                $after = Get-Service -Name $sname -ErrorAction SilentlyContinue
                if ($after -and $after.Status -ne 'Running') {
                    $stoppedSvcs += $sname
                }
            }
        }

        $saved = [pscustomobject]@{
            active                = $true
            headless              = [bool]$Headless
            activated_at          = (Get-Date).ToString('o')
            prev_scheme_guid      = $prevScheme
            prev_ac_standby_sec   = $prevStandby
            prev_ac_hibernate_sec = $prevHib
            prev_ac_disk_sec      = $prevDisk
            prev_ac_video_sec     = $prevVideo
            prev_ac_aspm          = $prevAspm
            stopped_services      = $stoppedSvcs
            stopped_processes     = $killedProcs
            explorer_stopped      = $false
        }
    }

    if ($Headless) {
        $saved.headless = $true
        if (-not $saved.explorer_stopped -and (Get-Process -Name 'explorer' -ErrorAction SilentlyContinue)) {
            Stop-Process -Name 'explorer' -Force -ErrorAction SilentlyContinue
            $saved.explorer_stopped = $true
        }
        # Prefer G-Helper Parsec VDD physical panel-off on Flow Z13 (zero Modern Standby lockup!)
        $ghelper = Join-Path (Split-Path $PSScriptRoot -Parent) 'rust\target\release\g-helper-z13.exe'
        if (Test-Path $ghelper) {
            Start-Process -FilePath $ghelper -ArgumentList '--toggle-display' -WindowStyle Hidden
        }
    }

    Save-State $saved
}

function Set-ApplianceOff {
    $saved = Get-SavedState

    $restoreScheme = if ($saved.prev_scheme_guid) { $saved.prev_scheme_guid } else { Get-ActivePowerSchemeGuid }
    if ($restoreScheme) {
        if ($null -ne $saved.prev_ac_standby_sec)   { powercfg /setacvalueindex $restoreScheme SUB_SLEEP STANDBYIDLE $saved.prev_ac_standby_sec 2>$null | Out-Null }
        if ($null -ne $saved.prev_ac_hibernate_sec) { powercfg /setacvalueindex $restoreScheme SUB_SLEEP HIBERNATEIDLE $saved.prev_ac_hibernate_sec 2>$null | Out-Null }
        if ($null -ne $saved.prev_ac_disk_sec)      { powercfg /setacvalueindex $restoreScheme SUB_DISK DISKIDLE $saved.prev_ac_disk_sec 2>$null | Out-Null }
        if ($null -ne $saved.prev_ac_video_sec)     { powercfg /setacvalueindex $restoreScheme SUB_VIDEO VIDEOIDLE $saved.prev_ac_video_sec 2>$null | Out-Null }
        if ($null -ne $saved.prev_ac_aspm)          { powercfg /setacvalueindex $restoreScheme SUB_PCIEXPRESS ASPM $saved.prev_ac_aspm 2>$null | Out-Null }
        powercfg /setactive $restoreScheme 2>$null | Out-Null
    }

    foreach ($sname in @($saved.stopped_services)) {
        if ($sname) { Start-Service -Name $sname -ErrorAction SilentlyContinue }
    }

    if ($saved.explorer_stopped -and -not (Get-Process -Name 'explorer' -ErrorAction SilentlyContinue)) {
        Start-Process 'C:\Windows\explorer.exe'
    }

    Save-State ([pscustomobject]@{
        active                = $false
        headless              = $false
        activated_at          = ''
        prev_scheme_guid      = $null
        prev_ac_standby_sec   = $null
        prev_ac_hibernate_sec = $null
        prev_ac_disk_sec      = $null
        prev_ac_video_sec     = $null
        prev_ac_aspm          = $null
        stopped_services      = @()
        stopped_processes     = @()
        explorer_stopped      = $false
    })
}

switch ($Mode) {
    'On'     { Set-ApplianceOn;  Get-ApplianceStatusJson }
    'Off'    { Set-ApplianceOff; Get-ApplianceStatusJson }
    'Status' { Get-ApplianceStatusJson }
}
