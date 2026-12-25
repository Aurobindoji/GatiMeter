# GatiMeter

![icon](res/gatimeter-256.png)

**हिंदी** · [English](#english)

Windows taskbar पर network speed, system का load और SSD लेखन की चेतावनी, **बिना किसी kernel driver के**।

GatiMeter (गति = speed) upload/download speed, CPU, memory, GPU और disk का load तथा CPU/GPU/disk का तापमान
taskbar में tray icons के पास, या एक छोटी floating window में दिखाता है। कोई program लगातार SSD पर भारी लेखन करे तो
वह भी बताता है।

* **Menu:** taskbar के readout, floating window या tray icon पर right-click करें। Double-click से Task Manager खुलता है।
* **भाषा:** Menu > *Language / भाषा* > हिंदी।
* **रोज़ की data सीमा:** Menu > *रोज़ की data सीमा* में 1 से 5 GB चुनें; 80% और 100% पर सूचना मिलेगी (SIM के daily data के लिए)।
* **SSD लेखन चेतावनी:** पहले से चालू है। सामान्य programs को *अनदेखे programs* में जोड़ सकते हैं।
* Settings और history `%APPDATA%\GatiMeter` में रहती हैं। पुराने version की settings और history अपने आप चलती रहती हैं।

---

## English

Network speed, system load and SSD-write warnings on the Windows taskbar, with **no kernel driver**.

GatiMeter shows upload/download speed, CPU, memory, GPU and disk load, and CPU/GPU/disk temperatures, either inside
the taskbar next to the tray icons or in a small floating window. It also warns when a program keeps writing heavily
to your SSD, and when today's traffic reaches a limit you set.

### Why

Some taskbar monitors read temperatures through the WinRing0 kernel driver, which Microsoft Defender flags
(`HackTool:Win32/Winring0`) as a known vulnerable driver. GatiMeter installs and loads no driver. Every value comes
from user-mode Windows interfaces, so it runs without admin rights.

### Values and where they come from

| Item | Source |
|---|---|
| Upload / download | `GetIfTable2` byte counters, each adapter followed on its own |
| CPU usage | PDH `% Processor Utility` (what Task Manager shows) |
| Memory | `GlobalMemoryStatusEx` |
| GPU usage | PDH `GPU Engine` counters, busiest engine |
| Disk activity | PDH `PhysicalDisk % Idle Time`, busiest disk |
| GPU temperature | the display driver's performance data (`D3DKMTQueryAdapterInfo`) |
| Disk temperature | `IOCTL_STORAGE_QUERY_PROPERTY` (NVMe, most SATA SSDs); a sleeping disk is not woken up |
| CPU temperature | ACPI thermal zone: **approximate**; many PCs report a fixed value |

Readings Windows does not give are shown as `--`. `GatiMeter.exe --probe > probe.txt` shows what your PC reports.

### Use

* Right-click the readout or the tray icon for the menu; double-click opens Task Manager; hover for details.
* **Items to show** and **Ignored programs** have tick boxes; the menu stays open while you change several.
* **Arrange items** sets the order. The taskbar fills column by column, top then bottom.
* High load and high temperatures turn amber and red (*Appearance* switches that off).
* **Daily data limit** tells you at 80 % and 100 % of the chosen amount, for mobile plans with a daily quota.
* The floating window sticks to screen edges, hides behind full-screen programs, and returns with its monitor.
* The traffic history shows bars per day and month. F5 refreshes it, Esc closes it.
* Menus and windows follow the Windows dark or light app theme, in English or Hindi.

### SSD write warning

On by default. It looks for a program that keeps writing to the SSDs, such as a driver that rewrites its log file over
and over:

* Every 10 seconds it reads every program's write counter (no admin rights; SYSTEM services included) and what the
  SSDs really wrote.
* The processes of one program are added up, also short-lived ones; `svchost.exe` services stay separate.
* What the SSDs wrote is shared out among the programs that write steadily, the most believable first. Details:
  [docs/spec.md](docs/spec.md).
* It warns when a program's estimated share stays above the limit (1, 2, 5 or 10 GB per hour) for 15 minutes, and
  again every hour. One big file copy does not count.

Without admin rights Windows does not say which file a program writes, so the report names the program. Resource
Monitor (`resmon`, Disk tab) shows the file. GatiMeter only reads and warns; it never stops a program.

### Files

In `%APPDATA%\GatiMeter`: `settings.ini`, `history.csv`, `write_alerts.csv`, and `crash.log` if it ever crashes. Each
save keeps the previous version as `.bak`; a damaged file is put aside, never overwritten.
`--data-dir <folder>` keeps everything in another folder (portable use).

### Build

Needs Rust. With the MSVC toolchain also the Windows SDK, with the GNU toolchain also MinGW (`windres`).

```
cargo test
cargo build --release
```

The program is `target\release\GatiMeter.exe`, a single file. `python tools/make_icon.py` redraws the icon.

### Limits

* Built for Windows 11. On Windows 10 the readout covers the right end of the task-button area.
* Only the main taskbar, not those on other monitors. With very many open windows it can cover task buttons.
* The exe is not code-signed, so SmartScreen may ask once.

### Clean room

GatiMeter was written from a feature description ([docs/spec.md](docs/spec.md)), not from another monitor's source
code.

### Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).
