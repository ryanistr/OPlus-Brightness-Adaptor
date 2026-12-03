# OPlus-Brightness-Adaptor

This fixes the brightness slider and AOD brightness on OxygenOS and ColorOS ports for MediaTek devices.

Technical details are in [HOW_IT_WORKS.md](HOW_IT_WORKS.md).

## Install

Download the package from the [Latest Release](https://github.com/ryanistr/OPlus-Brightness-Adaptor/releases/latest).

Copy these files into your vendor tree:

```text
vendor/bin/hw/vendor.xia.display.adaptor-V7@1.2-service
vendor/etc/init/init.xia.display.adaptor.rc
vendor/etc/vintf/manifest/manifest_rianixia_displaypanelfeature_aidl.xml
```

Set the binary to `0755` and the two config files to `0644`. Keep the stock MediaTek Light HAL. Reboot after flashing.

If your repacker needs a file context entry, see [HOW_IT_WORKS.md](HOW_IT_WORKS.md).

## Settings

Each property takes `1` to turn it on and `0` to turn it off unless noted.

| Property | What it does |
|---|---|
| `persist.sys.rianixia.obright_min` | Sets the lowest brightness. Use a raw backlight number. |
| `persist.sys.rianixia.obright_max` | Sets the highest brightness. Use a raw backlight number. |
| `persist.sys.rianixia.obright_aod` | Sets the AOD brightness while the screen is dimmed. Unset, `0`, or `-1` uses the panel minimum. |
| `persist.sys.rianixia.doze_brightness` | Fallback alias for AOD brightness while the screen is dimmed. |
| `persist.sys.rianixia.aod_support` | Turns AOD on or off. |
| `persist.sys.rianixia.aod_panoramic_support` | Turns Full-Screen/Panoramic AOD on or off. |
| `persist.sys.rianixia.aod_all_day_support` | Turns all-day AOD on or off. |
| `persist.sys.rianixia.aod_doze_only` | Keeps AOD in the DOZE state. |
| `persist.sys.rianixia.debug` | Turns debug logs on or off. |

Every property also works with a `persist.vendor.rianixia.*` name. If both are set, the vendor name wins.

Restart the service after changing `obright_min` or `obright_max`:

```bash
adb shell stop xia.display.adaptor && adb shell start xia.display.adaptor
```

## Debug logs

```bash
adb shell setprop persist.sys.rianixia.debug 1
adb logcat -s Xia-DisplayAdaptor
```

## If the slider does nothing

Check for permission denials with `adb shell dmesg | grep -i "avc: denied"`. The service needs access to the backlight node.
