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

- **New** creates a machine: name, operating system, memory, processors, disk, and installation medium. New machines use UEFI firmware.
- **Start**, **Pause**, and **Shut Down** are in the toolbar and the **Machine** menu, which also has **Resume** and **Force Stop…**.
- **Settings** changes a powered-off machine: hardware, disks, networks, USB devices, TPM, Secure Boot, shared folders, and more.
- **Import** and **Templates** are in the **File** menu; **Clone** and **Export** in the **Machine** menu and the toolbar. **Storage** and **Networks** in the **Machine** menu manage disks, pools, and virtual networks.
- **Remove** unregisters a machine and keeps its disks, unless you also choose to delete them; that is confirmed separately.

### Console

The console of a machine opens in its own window after it starts (**Preferences > Display** turns this off). **Open Console** opens it at any time while the machine runs. Click the screen to capture keyboard and mouse; press **Right Alt+Enter** to release them (changeable in Preferences). Closing a console, or Veyron, does not stop the machine unless you set up automatic shutdown.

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

The GPU stays with Linux while the machine is off, moves to the machine when you start it, and comes back when the machine stops, without a restart. This needs **DynamicGPU**, a separate project (see [INSTALL.md](INSTALL.md#dynamicgpu-optional)).

**Before the first switch**, confirm the GPU roles in DynamicGPU's own menu (`sudo ./dynamicgpu` in its folder, or `sudo dynamicgpu menu`). Veyron reads those roles and never sets them. Until they are confirmed, Veyron shows *Role not confirmed in DynamicGPU* and refuses to switch.

1. In **GPUs**, select the GPU. **Runtime switching** shows whether DynamicGPU can move it, and why not.
2. Select a powered-off machine and choose **Assign for runtime switching…**. This only saves the definition; nothing moves.
3. Choose **Start with GPU…**. A review lists every check: the GPU and its devices, how it will be moved, the processes that use it, and the GPU DynamicGPU is authorized to move. Nothing happens until you confirm.
4. Confirm, and enter your password when your desktop asks for it. DynamicGPU moves the GPU; Veyron starts the machine only after DynamicGPU's own verification, its saved record, and Veyron's look at the drivers all agree.
5. Shut the machine down. While Veyron is open, the GPU returns to Linux after you enter your password again. Otherwise choose **Return GPU to host…** later.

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

While Linux has DynamicGPU's primary GPU, you can start a single program on it, such as a game or a benchmark, without moving anything. The desktop and every other program stay on the host GPU.

1. In **GPUs**, select the primary GPU. **Programs on this GPU** shows the checks: confirmed roles, an NVIDIA GPU, a DynamicGPU that has `dynamicgpu run`, Linux owning the whole GPU on the `nvidia` driver, and its device files.
2. Type the program and its arguments into **Run on this GPU**, for example `vkcube`, `~/GravityMark/GravityMark.x64 -vk`, or `sh -c 'vkcube --c 300'`, and choose **Run on GPU**. No password is needed. Quotes work like in a terminal; variables, pipes, and redirections need `sh -c '…'`.
3. The status line says when the program runs on the GPU, with its process number. Its output goes to `~/.local/state/veyron/programs/<program>.log`.

While such a program, or anything it started, runs, **Start with GPU…** is refused and the GPUs window lists them. Close them first. Programs cannot start while a machine has the GPU or a transfer runs. Only NVIDIA primary GPUs are supported; for Steam games, use the launch option `dynamicgpu run -- %command%`.

## Troubleshooting

| Problem | What to do |
|---|---|
| Veyron does not appear after starting it | A notification explains why. The details are in `~/.local/state/veyron/veyron.log`. Running `veyron` in a terminal shows the same message |
| "Veyron could not connect to qemu:///…" | Run the System Check. Usually libvirt is not running (`sudo systemctl enable --now libvirtd.socket`) or you are not in the `libvirt` group (sign out and in after joining) |
| No machines are listed | Machines of the other connection are not shown; switch it in **Preferences** |
| A machine runs slowly | The System Check shows whether KVM is available and usable by you |
| A Browse button does nothing | Install `xdg-desktop-portal` with your desktop's portal, or `kdialog` or `zenity` |
| A GPU cannot be assigned | **GPUs** shows each failed check with the reason; often the IOMMU is off, or the GPU drives a screen |
| DynamicGPU is "not found" | Install it, or choose its folder in **Preferences > GPU** |
| "Role not confirmed in DynamicGPU" | Start DynamicGPU's menu once (`sudo ./dynamicgpu`, or `sudo dynamicgpu menu`) and confirm the roles |
| A GPU switch ended as Unknown | **Return GPU to host…**; if refused, restart the computer |
| **Run on GPU** is disabled | The checks under **Programs on this GPU** say why: the GPU must be DynamicGPU's NVIDIA primary GPU, with Linux, on the `nvidia` driver |
| A program started with **Run on GPU** still uses the Intel GPU | It handed its work to a copy that was already running; close that first. Its output is in `~/.local/state/veyron/programs/` |
| "Programs started on this GPU … are still running" | Close them, and whatever they started; the GPUs window lists them |

For a bug report, attach the exported System Check report and `~/.local/state/veyron/veyron.log`. Neither contains passwords or disk contents.

## Files

See [INSTALL.md](INSTALL.md#your-data) for where Veyron keeps its data, and how to remove it.
