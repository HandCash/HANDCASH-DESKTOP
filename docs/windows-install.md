# Installing HandCash Desktop on Windows

Step-by-step guide for installing and starting HandCash Desktop on Windows.

## System requirements

- **Windows 10 or Windows 11 (64-bit / x64)**
- Current GPU driver with DirectX 12 or Vulkan support (for the `aeon-native` Vello renderer)
- An internet connection for chain sync and swaps

> **Architecture note:** Automated tag releases build `x64` only (`HandCash-<version>-x64-win.zip`). Windows on ARM (`arm64`) is built only when the **Release Windows** workflow is manually dispatched with `all_arches` enabled.

## 1. Download the release ZIP

1. Open [HandCash Desktop Releases on GitHub](https://github.com/HandCash/HANDCASH-DESKTOP/releases).
2. Choose the latest release that includes a Windows asset named **`HandCash-<version>-x64-win.zip`**.
   - If a brand-new pre-release (for example `v2.0.0` while only the Linux archive is uploaded) does not yet have a `-win.zip` attached, wait for the **Release Windows** workflow to upload it or pick an earlier release that includes it.
3. Download `HandCash-<version>-x64-win.zip` to your **Downloads** folder.

## 2. Extract the archive

1. Right-click `HandCash-<version>-x64-win.zip` and choose **Extract All…**.
2. Extract to a permanent folder you can find easily, such as `C:\Users\<you>\Apps\HandCash` (do not launch directly from inside the ZIP preview window).
3. Confirm that the extracted `HandCash` folder contains `handcash-aeon.exe` and `HandCash.cmd`.

## 3. Launch HandCash Desktop

1. Open the extracted `HandCash` folder and double-click **`HandCash.cmd`** (or `handcash-aeon.exe` directly).
2. Because the portable ZIP is currently **unsigned**, Windows SmartScreen may show **Windows protected your PC**:
   - Confirm the download came from `github.com/HandCash/HANDCASH-DESKTOP/releases`.
   - Click **More info**, then **Run anyway**.

## 4. First-time wallet setup

1. Choose whether to **create a new wallet** or **restore an existing wallet** using your 24-word recovery phrase or 2-of-3 key slices.
2. Write down and store your 24-word recovery phrase (and/or key slices) offline before depositing funds.
3. Optionally enable encrypted **BRC-39 history backup** in Settings for multi-device account recovery and remittance history.
4. When a compatible web app or browser extension connects, HandCash Desktop serves the local BRC-100 bridge on `http://127.0.0.1:3321` (and `https://127.0.0.1:2121`) and prompts you to approve each origin before granting protected permissions.

## Updating and uninstalling

- **Updating:** Close HandCash Desktop, download the newer `HandCash-<version>-x64-win.zip`, extract it, and replace the contents of your `HandCash` folder. Your encrypted wallet data stays separately in your Windows user profile directory, not inside the app folder.
- **Uninstalling:** Close HandCash Desktop and delete the extracted `HandCash` folder. Back up your recovery phrase before removing wallet data from your user profile directory.

## Build from source

Developers who want to compile HandCash Desktop themselves (requires Rust **1.89+**) can follow [Build from Source in README.md](../README.md#build-from-source).
