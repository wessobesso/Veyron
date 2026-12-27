# Veyron user guide

Veyron manages virtual machines that run with QEMU and KVM through libvirt. To install it, see [INSTALL.md](INSTALL.md).

## First start

Start **Veyron** from the application menu. The first time, the **System Check** opens next to the main window. It lists:

- **Needs attention**: something Veyron cannot work without, such as QEMU, KVM, or the libvirt library. Each item says which package or command fixes it.
- **Optional, not available**: something only a feature needs, such as `swtpm` for a virtual TPM, `virtiofsd` for shared folders, an active IOMMU for GPU passthrough, or DynamicGPU for runtime GPU switching.
- **Note**: information, such as an operating system that is not tested.
- **OK**: everything that is ready.

The check only reads. It never installs packages, joins groups, starts services, or changes GPU settings. It opens again at every start while something required is missing, and at any time from **Help > System Check**. **Export report** saves it as a text file without secrets, for a bug report.

## Connections

Veyron talks to one libvirt connection at a time; **Preferences** switches between them.

- `qemu:///session` (the default): machines run as you. No administrator rights are involved, but your user must be able to use `/dev/kvm`, and GPU passthrough is not possible.
- `qemu:///system`: machines run under the system libvirt service. Needed for GPU passthrough and for bridged networks. Join the `libvirt` group to use it without a prompt (see [INSTALL.md](INSTALL.md#after-installing)).

If Veyron cannot connect, the main window says why and what to check.

## Virtual machines

- **New** creates a machine: name, operating system, memory, processors, disk, and installation medium. New machines use UEFI firmware. Choose **Windows 11** as the operating system to get what its Setup requires (see [Windows 11 and Secure Boot](#windows-11-and-secure-boot)).
- **Start**, **Pause**, and **Shut Down** are in the toolbar and the **Machine** menu, which also has **Resume** and **Force Stop…**.
- **Settings** changes a powered-off machine: hardware, disks, networks, USB devices, TPM, Secure Boot, shared folders, and more.
- **Import** and **Templates** are in the **File** menu; **Clone** and **Export** in the **Machine** menu and the toolbar. **Storage** and **Networks** in the **Machine** menu manage disks, pools, and virtual networks.
- **Remove** unregisters a machine and keeps its disks, unless you also choose to delete them; that is confirmed separately.

### Machines that are left alone

A machine runs until the guest shuts down or you stop it. Closing the console, minimizing a window, or quitting Veyron does not pause it.

The guest can still go to sleep by itself, as Windows does after some time without input. It is then **Asleep**: its programs stand still, and **Resume** wakes it. With a passed-through GPU it may not wake up again, and then only **Force Stop…** is left. To prevent this, shut the machine down, open **Settings > Advanced**, and turn off **Let the guest sleep and hibernate**. New machines have it off.

If a machine stopped without a request, **State** in its details says why. `~/.local/state/veyron/veyron.log` lists every change with its time and reason while Veyron is open.

### Console

The console of a machine opens in its own window after it starts (**Preferences > Display** turns this off). **Open Console** opens it at any time while the machine runs. Click the screen to capture keyboard and mouse; press **Right Alt+Enter** to release them (changeable in Preferences). Closing a console, or Veyron, does not stop the machine unless you set up automatic shutdown.

**Mouse and keyboard**, the list at the right above the picture, decides what else releases them. It applies at once, without a restart, and each machine keeps its own choice:

| Mode | The mouse | Released by |
|---|---|---|
| **Locked capture** (default) | Stays inside the picture of the machine | **Right Alt+Enter** |
| **Automatic release** | Can leave the window | **Right Alt+Enter**, a click outside of the picture, or leaving through the top edge to the title bar |

In both modes they are also released when another window gets the keyboard, the connection ends, or you open this list. A locked capture keeps the mouse away from everything else in the window, so press **Right Alt+Enter** before you use the buttons above the picture, such as **Ctrl+Alt+Del**.

**Fullscreen** shows only the picture of the machine. To get the bar with the buttons, release the mouse with **Right Alt+Enter** and move it to the top edge of the screen. The bar stays while the mouse is over it and goes away shortly after; **Exit Fullscreen** is in it. Without a connection it is always visible. The fullscreen shortcut of KDE Plasma works as well.

While the keyboard is captured, F1 to F12 go to the machine, alone and with Ctrl, Shift, or Alt, and KDE Plasma (Wayland) passes its own shortcuts on. Two things are out of reach:

- **Symbols on the function keys.** On many laptops, F1 to F12 send volume or brightness instead, unless you hold **Fn** or switch Fn lock (often **Fn+Esc**). The keyboard decides this, not Veyron. The line above the picture says so when it happens.
- **Ctrl+Alt+F1 to F12.** The desktop switches to a text console with these and never passes them on.

### Windows 11 and Secure Boot

Windows 11 Setup requires UEFI, Secure Boot, a TPM 2.0, 2 processors, 4 GiB of memory, and a 64 GiB disk. With **Windows 11** selected in step 1 of **New**, Veyron chooses all of this. Step 5, **Firmware and chipset**, has the switches for **Secure Boot** and **Virtual TPM 2.0** and says what is missing if you change something.

Secure Boot needs three things, and Veyron takes care of the first two:

1. **UEFI firmware that supports it**, with the Q35 chipset. Legacy BIOS has no Secure Boot. Veyron finds the installed firmware by itself; on Arch Linux it is in `edk2-ovmf`. If it does not support Secure Boot, the switch is disabled and says why.
2. **Enrolled keys.** Without keys the firmware checks nothing, and Windows reports Secure Boot as off. The firmware of Arch Linux comes without keys, so a new machine with Secure Boot gets the public keys of Microsoft, which Windows and most large Linux distributions are signed for.
3. **A signed system.** Installation media without a signature, such as that of Arch Linux, does not start. Leave Secure Boot off for those.

**An existing machine**: power it off and open **Settings > System**. The line under **Secure Boot** shows the present state, read from the machine's own UEFI variables, not only from its definition:

| State | Meaning |
|---|---|
| On | The firmware supports it, and keys are enrolled |
| Not active: no keys | The firmware supports it, but checks nothing. Tick **Enroll Microsoft's Secure Boot keys** to change that |
| Off in the firmware menu | Switched off inside the machine. Press **Esc** while it starts and open *Device Manager > Secure Boot Configuration* |
| On, not verified / Unknown | Neither your user nor libvirt can read the UEFI variables here, for example because their folder is in no storage pool. Enrolling keys still works in most cases |

- Switching Secure Boot on or off keeps the UEFI variables, with boot entries and keys, as they are.
- Enrolling keys never writes to them. The machine gets a new file beside the old one, `…-secureboot_VARS.fd`, with the same contents and the keys. The old file stays, as a way back. Veyron does this through libvirt, also in `/var/lib/libvirt/images`: no password and no change of permissions is needed. If anything fails, the machine stays as it was and the new file is removed.
- Existing keys are never replaced. Enroll keys of your own in the firmware menu of the machine.
- Before you save, the window names what the change can disrupt. If the guest uses BitLocker, have its recovery key ready. A change between legacy BIOS and UEFI usually keeps an installed system from starting.

### Drivers for the Windows installation

Windows has no drivers for VirtIO, the fast virtual disk and network. Without them, Windows Setup shows an empty list of disks. They are on a disc of their own, `virtio-win.iso`.

When you choose Windows in **New**, or a Windows disc as the installation media, Veyron looks for this file where distributions install it, beside the Windows ISO, and in your home folder. It checks that the disc contains the driver for your disk and version of Windows. Step 2 shows the result.

| Disk connection in step 4 | Driver | In Windows Setup |
|---|---|---|
| **Automatic**, with a driver disc: VirtIO | `viostor` | Load the driver once, see below |
| **Automatic**, without one: SATA | None | The disk is there at once. Slower than VirtIO. The network uses an emulated Intel adapter |
| **VirtIO SCSI** | `vioscsi` | Load the driver once |

**Loading the driver.** Where Setup asks for the location, choose **Load driver**, then **Browse**, open the CD drive *virtio-win*, and select `viostor\w11\amd64` (`vioscsi\w11\amd64` for VirtIO SCSI; `w10` for Windows 10). The disk appears. If Setup asks for a network later, do the same with `NetKVM\w11\amd64`. In the finished Windows, run `virtio-win-guest-tools.exe` from the disc for all other drivers and the guest agent.

**Getting the disc.** **Open download page** opens the folder of the Fedora project in your browser. Download `virtio-win.iso`, then choose **Search again**. Veyron downloads nothing by itself. The file can stay in **Downloads**.

If you select VirtIO without a usable driver disc, the review warns you, and the machine is created only after you confirm that.

**An existing machine**: power it off and open **Settings > Storage**. There you can attach, replace, or detach the driver disc; the installation media stays as it is. If nothing is installed yet, you can also change **Primary disk bus** to *sata* instead. An installed Windows does not start from a VirtIO disk unless it already has the driver. A deleted driver disc does not keep the machine from starting.

### Screen size of Windows

The desktop of the machine follows the size of the console window if the guest can do it. Windows needs four things. The first is part of new machines with a SPICE display; the others are on the disc with the VirtIO drivers, here `E:`.

1. **The SPICE agent channel**: **Settings**, with the machine powered off, for machines that were created before version 0.1.2.
2. **The VirtIO serial driver** `E:\vioserial\w11\amd64\vioser.inf`. SPICE Guest Tools 0.141 contains an old one that Windows 11 refuses with Secure Boot (code 52 in the Device Manager). Its agent then stops, although it is installed.
3. **The SPICE agent**, service *SPICE VDAgent*, from SPICE Guest Tools. Restart Windows after the driver was replaced.
4. **For a VirtIO GPU**, its driver `E:\viogpudo\w11\amd64\viogpudo.inf` and its resolution service. The driver does not install the service: copy `vgpusrv.exe` and `viogpuap.exe` from the same folder to a folder of their own in `C:\Program Files`, and run `vgpusrv.exe -i` there as administrator.

Windows gets the real pixels of your display, so the picture is sharp. If everything is small, choose the scale of your desktop also in Windows, under **Settings > System > Display**.

## Export and import

### Export

Power the machine off and choose **Machine > Export**. The window proposes a folder and the disks; installation media are left out. **Export** writes `<name>-export`:

| In the package | |
|---|---|
| `domain.xml` | The configuration, without passwords |
| `disks/` | Each disk as one independent image. Unused space takes no room on file systems with sparse files |
| `nvram/` | The UEFI variables: boot entries and Secure Boot keys |
| `manifest.json` | Size and SHA-256 checksum of every file, and what could not be included |

While it is written, the folder is named `<name>-export.partial` and contains a note not to import it. It gets its final name only after every disk was read back and checked. If the export is cancelled or fails, open it again and choose **Continue export**: finished disks are kept. **Discard unfinished export…** deletes them instead. An export never overwrites an earlier one.

*Configuration only* writes just the definition. It cannot bring a machine to another computer.

To move the package, copy the folder, or pack it with `tar`; Veyron imports both.

### Import

Choose **File > Import virtual machine…**, select the source, and choose **Review**. Veyron checks the whole package without changing anything and shows the plan: where the disks go, what already exists, and what is adapted to this computer. **Change options…** sets another name, storage pool, folder, or disk format; the defaults are a new folder `<name>-import` in the pool `default` and qcow2.

**Import** then does everything without further questions: it copies and checks the disks, creates the folder through libvirt where you may not write yourself, defines the machine, reads it back, and lets libvirt check that it could start. The machine is not started. If a step fails, nothing half-finished is registered. The window shows which disks are done, and **Continue import** resumes. The source is never changed.

- **Name, UUID, and MAC addresses** are kept if they are free on this computer, and replaced otherwise. If you will run the original and the copy on the same network, choose *Always give the machine a new UUID and MAC addresses*. Windows may ask for activation after such a change.
- **Machine type, emulator, networks, and shared folders** are replaced or removed if this computer does not have them. The plan names each change.
- **Extra QEMU options.** Files that they name, such as ACPI tables, are part of an export since Veyron 0.1.2. Older exports lack them: the import warns about each option it has to leave out. To keep one, copy the file from the original computer to the path in the warning and choose **Review** again. This matters for NVIDIA laptop GPUs, which can stop with Code 43 in Windows without the machine's battery table. Options that connect to the socket of another program need that program on this computer.
- **TPM.** Its contents are never exported, and the machine gets a new, empty one. Have the BitLocker recovery key ready, or suspend BitLocker before the export. A Windows Hello PIN has to be set again.
- **GPU.** A GPU belongs to a computer, not to a package. If this computer has exactly one GPU of the same model and it can be used safely, it is assigned again; otherwise the plan says what to do. See [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md#exported-and-imported-machines).
- **Packages of earlier versions** can be imported. They have no checksums and no UEFI variables; Windows then starts from its default boot file.

Not possible: exporting a running machine, block devices, network disks, or encrypted images, and importing snapshots. On FAT32 a disk larger than 4 GiB cannot be stored.

## GPU passthrough

A virtual machine can use one of the computer's GPUs directly. This needs:

- **Two GPUs**: one keeps the Linux desktop, the other goes to the machine. Veyron never gives away the GPU that shows your desktop.
- **An active IOMMU**: enable VT-d (Intel) or AMD-Vi (AMD) in the firmware settings, and add `intel_iommu=on` (Intel) or `iommu=pt` (AMD) to the kernel command line if your distribution does not already. The System Check shows whether it is active.
- **A clean IOMMU group**: the GPU's group may contain only the GPU and its own functions, such as its audio device.
- **`qemu:///system`**.

Open **Machine > GPUs…**. Each GPU shows its address, driver, the screens it drives, which machines use it, and, when DynamicGPU is installed, its role: **Stays with Linux** or **Can move to a virtual machine**. Select a GPU to see every check, marked *Supported*, *Not verified*, *Requires configuration*, or *Unsupported*, with the reason.

There are two ways to give a GPU to a machine.

### Permanent assignment

The GPU belongs to one machine. It must be bound to `vfio-pci` on the host before the machine starts, which you set up yourself (Veyron never changes host drivers, boot settings, or kernel parameters).

1. In **GPUs**, select the GPU and a powered-off machine.
2. Choose **Review assignment…**. The review shows exactly what will be added to the machine, and the steps you must do on the host.
3. Confirm. Veyron saves the definition, reads it back, and restores the previous one if libvirt stored something else.

A saved assignment means libvirt stored it. Whether the guest driver accepts the GPU depends on the hardware.

### Runtime GPU switching

The GPU stays with Linux while the machine is off, moves to the machine when you start it, and comes back when the machine stops, without a restart. **DynamicGPU**, which comes with the Veyron package, does this for NVIDIA GPUs beside a second GPU that keeps the desktop. Moving AMD and Intel GPUs is not supported.

**Before the first switch**, open **DynamicGPU** from the application menu (or run `dynamicgpu`) and follow its guided setup. Veyron reads the GPU roles you confirm there and never sets them. Until they are confirmed, Veyron shows *Role not confirmed in DynamicGPU* and refuses to switch. If DynamicGPU calls your computer unverified, switching works, but save your work first.

1. In **GPUs**, select the GPU. **Runtime switching** shows whether DynamicGPU can move it, and why not.
2. Select a powered-off machine and choose **Assign for runtime switching…**. This only saves the definition; nothing moves.
3. Choose **Start with GPU…**. A review lists every check: the GPU and its devices, how it will be moved, the processes that use it, and the GPU DynamicGPU is authorized to move. Nothing happens until you confirm.
4. Confirm, and enter your password when your desktop asks for it. DynamicGPU moves the GPU; Veyron starts the machine only after DynamicGPU's own verification, its saved record, and Veyron's look at the drivers all agree.
5. Shut the machine down. While Veyron is open, the GPU returns to Linux after you enter your password again. Otherwise choose **Return GPU to host…** later. You can also return it with `sudo dynamicgpu`: Veyron then notices that Linux has the GPU again.

**A machine that already has the GPU** needs no new assignment, and its devices do not have to be removed. If its definition contains exactly DynamicGPU's GPU, with all functions, choose **Start with GPU…** directly, also if the GPU was assigned permanently before; the definition is not changed. **Assign for runtime switching…** is optional for such a machine if its devices have `managed='no'`: it changes only Veyron's note, so that the machine is always treated as one for runtime switching. Nothing is ever assigned twice.

**Programs that use the GPU** have to be closed first, except those that DynamicGPU makes let go by itself: the sound server WirePlumber, if it only watches the GPU's audio, and the services of the NVIDIA driver. The checks name them.

**A GPU that you moved yourself** with `dynamicgpu switch-to-vm` is not returned by Veyron. Use `dynamicgpu switch-to-host`.

No other virtual machine may run during a switch. The ordinary **Start** is disabled for a machine set up for runtime switching.

**How a switch can end**

| Result | Meaning | What to do |
|---|---|---|
| Done | Verified by DynamicGPU and by Veyron | Nothing |
| Not started | Refused before anything changed, for example by a check, a wrong password, or roles confirmed for another GPU | Read the reason; fix it; try again |
| Undone | Failed, and DynamicGPU put the GPU back on Linux, verified | Read the reason before trying again |
| Unknown / needs attention | The GPU's state could not be confirmed | Choose **Return GPU to host…**. If that is refused, restart the computer. Do not try the switch again |

While a GPU's state is not verified, Veyron refuses every other use of it. Veyron never restarts the desktop, ends programs, or interrupts a running transfer. A success is never assumed from a finished command alone.

### Programs on the GPU

While Linux has DynamicGPU's primary GPU, you can start a single program on it, such as a game or a benchmark, without moving anything. The desktop and every other program stay on the host GPU, unless you switch on the automatic way:

**By themselves.** After `sudo dynamicgpu setup install` (see [INSTALL.md](INSTALL.md#programs-on-the-nvidia-gpu-by-themselves)), programs opened from the menu, the task bar, or a new terminal window use the NVIDIA GPU while Linux has it, and the host GPU while a machine has it.

- **Close them before Start with GPU….** Linux cannot give away a GPU that a program has open. More programs have it open now, for example browsers and games; the checks name them.
- **A program keeps its GPU until you close it.** After switching this on, and after the GPU has moved, close programs and terminal windows and open them again.
- **Browsers and apps built on Chromium**, in their Wayland mode, draw on the desktop's GPU, but still keep the NVIDIA GPU open. Started with `--ozone-platform=x11` they use the NVIDIA GPU.
- **These stay on the host GPU:** the desktop, programs started at login, Veyron, DynamicGPU, and Brave.

To add an exception, use Brave on the NVIDIA GPU, or switch all of this off, see `/usr/share/doc/dynamicgpu/docs/OFFLOAD.md`.

**One program, from Veyron:**

1. In **GPUs**, select the primary GPU. **Programs on this GPU** shows the checks: confirmed roles, an NVIDIA GPU, a DynamicGPU that has `dynamicgpu run`, Linux owning the whole GPU on the `nvidia` driver, and its device files.
2. Type the program and its arguments into **Run on this GPU**, for example `vkcube`, `~/GravityMark/GravityMark.x64 -vk`, or `sh -c 'vkcube --c 300'`, and choose **Run on GPU**. No password is needed. Quotes work like in a terminal; variables, pipes, and redirections need `sh -c '…'`.
3. The status line says when the program runs on the GPU, with its process number. Its output goes to `~/.local/state/veyron/programs/<program>.log`.

While such a program, or anything it started, runs, **Start with GPU…** is refused and the GPUs window lists them. Close them first. Programs cannot start while a machine has the GPU or a transfer runs. Only NVIDIA primary GPUs are supported; for Steam games, use the launch option `dynamicgpu run -- %command%`.

## Guests without a network

Machines of `qemu:///system` usually use the network `default`: libvirt gives them an address (DHCP), answers their DNS requests, and passes their connections on to the internet (NAT). A firewall on this computer can stop all three, although the machine and its driver are fine. **UFW does so by default**, and does not log it. CachyOS, among others, switches UFW on.

**Networks** shows this under **Guest connectivity**, with the exact rules that are missing. **Repair firewall rules…** adds them after you enter your password. For the network `default` they usually are:

```
ufw allow in on virbr0 proto udp to 0.0.0.0/0 port 67
ufw allow in on virbr0 from 192.168.122.0/24 to 192.168.122.1 port 53
ufw route allow in on virbr0 from 192.168.122.0/24
```

They apply only to guests of this network. The firewall stays on, and guests still cannot reach other services of this computer. To remove them, use `sudo ufw status numbered` and `sudo ufw delete <number>`.

Veyron also names a missing or stopped `dnsmasq`, a stopped network, and switched-off forwarding, and warns when you create or start a machine that will have no network. It cannot see the rules of a firewall that you set up yourself with `nft` or `iptables`. With firewalld, libvirt makes the rules by itself.

## Where ISO images can be

Anywhere you can open them, such as **Downloads**. Machines of `qemu:///system` run as an account of their own that cannot enter your home folder. Veyron takes care of that when you choose an ISO and before every start: it lets this account, and nobody else, pass through the closed folders on the way and read the ISO. It cannot list your folders, and the ISO stays where it is. When no machine uses the ISO any more, Veyron withdraws the permission.

Your password is needed only for a drive whose folder belongs to the system, such as `/run/media/<you>`. If you cancel, nothing is saved or started, and no GPU moves.

Veyron refuses, and says why, if the file belongs to another user, or lies on a network or phone folder that only you can use, or on a drive with a Windows file system that is closed to others. Copy the ISO to a folder of your own then.

`getfacl <folder>` shows the entry. Folders of a drive keep theirs until the drive is removed.

## Troubleshooting

| Problem | What to do |
|---|---|
| Veyron does not appear after starting it | A notification explains why. The details are in `~/.local/state/veyron/veyron.log`. Running `veyron` in a terminal shows the same message |
| "Veyron could not connect to qemu:///…" | Run the System Check. Usually libvirt is not running (`sudo systemctl enable --now libvirtd.socket`) or you are not in the `libvirt` group (sign out and in after joining) |
| No machines are listed | Machines of the other connection are not shown; switch it in **Preferences** |
| Windows keeps its resolution when the console window changes | See [Screen size of Windows](#screen-size-of-windows). A screen that Windows has switched off changes its size when it wakes up |
| Windows has an address that starts with 169.254, or a guest has no internet | Open **Networks** and select the network. **Guest connectivity** names the reason. See [Guests without a network](#guests-without-a-network) |
| "The virtual machine cannot use its files" | The message names the file or folder and the reason. See [Where ISO images can be](#where-iso-images-can-be) |
| A machine runs slowly | The System Check shows whether KVM is available and usable by you |
| A Browse button does nothing | Install `xdg-desktop-portal` with your desktop's portal, or `kdialog` or `zenity` |
| A GPU cannot be assigned | **GPUs** shows each failed check with the reason; often the IOMMU is off, or the GPU drives a screen |
| DynamicGPU is "not found" | The package installs it as `/usr/bin/dynamicgpu`; reinstall Veyron's package, or, in a build from source, choose a DynamicGPU folder in **Preferences > GPU** |
| "DynamicGPU 0.1.0 or newer" is needed | An older DynamicGPU was found, for example in a folder chosen in **Preferences > GPU**. Clear that folder to use the packaged one |
| Moving this GPU is not supported | It is an AMD or Intel GPU. Permanent passthrough may still work |
| "Role not confirmed in DynamicGPU" | Open DynamicGPU from the application menu once and confirm the roles |
| An import or export was interrupted | Open it again: it lists what is done and continues with the rest |
| An imported Windows asks for a BitLocker key or a new PIN | The TPM is new. See [Export and import](#export-and-import) |
| A GPU switch ended as Unknown | **Return GPU to host…**; if refused, restart the computer |
| **Run on GPU** is disabled | The checks under **Programs on this GPU** say why: the GPU must be DynamicGPU's NVIDIA primary GPU, with Linux, on the `nvidia` driver |
| A program started with **Run on GPU** still uses the Intel GPU | It handed its work to a copy that was already running; close that first. Its output is in `~/.local/state/veyron/programs/` |
| "Programs started on this GPU … are still running" | Close them, and whatever they started; the GPUs window lists them |

For a bug report, attach the exported System Check report and `~/.local/state/veyron/veyron.log`. Neither contains passwords or disk contents.

## Files

See [INSTALL.md](INSTALL.md#your-data) for where Veyron keeps its data, and how to remove it.
