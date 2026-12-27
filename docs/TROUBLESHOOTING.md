# Troubleshooting

## My microphone isn't listed

Click "Refresh", or "Not listed?" beside it for the usual causes.

## An application doesn't offer the virtual mic

Many applications enumerate input devices only at startup. Turn the virtual mic on first, then restart the application.

## An application still picks up the noise

It is probably recording from your real microphone. Select the virtual mic in the application's own audio settings. If it offers no choice and follows your system's default input, turn on "System Default Mic" in Spectral and, if the virtual mic is already on, click "Apply".

## My multi-channel audio interface behaves oddly

When the session manager splits an interface's inputs into separate sources, each shows up as its own labeled entry ("EVO4 Mic 1", "EVO4 Line 1", …) — pick the one your mic is plugged into.

When the interface appears as a single multi-channel device instead (e.g. "Analog Surround 4.0"), Spectral captures its native channel count and averages only the first two channels into the virtual mic — on such interfaces those are the physical mic preamps, while the later channels usually carry loopback or monitor returns that must not bleed into the microphone. Plug your mic into one of the first two inputs.

## My microphone was unplugged

Spectral keeps the virtual mic in place and goes quiet for about 30 seconds, so whatever is using it does not lose the device. Plug the microphone back in within that window and it picks up where it left off. Past it the mic stops, and you enable it again once the device is back.

## The device list is stale after a PipeWire restart

After something like `systemctl --user restart pipewire`, the list shows devices that no longer exist. Enabling still works — Spectral remembers your device by a name that survives the restart — but click "Refresh" if you want the list itself to be accurate before picking a different device.

## Something failed and I want to know why

The window shows the full message, with diagnostic text to copy into a bug report. "Copy diagnostic text" at the bottom of Help copies the same text at any time. The daemon also logs to `$XDG_RUNTIME_DIR/spectral-daemon.log`.

On a Flatpak install that path is inside the sandbox, so a host terminal cannot open it. Read it through the sandbox instead:

```bash
flatpak run --command=cat io.github.mmclinton.Spectral \
    /run/user/$(id -u)/spectral-daemon.log
```

## Where are my voice-test recordings?

Under `$XDG_STATE_HOME/spectral/recordings`, which is `~/.local/state/spectral/recordings` unless you have set it. A Flatpak install keeps them under `~/.var/app/io.github.mmclinton.Spectral/.local/state/spectral/recordings`.

## Known limitations

- After you turn "System Default Mic" off, your previous input stays the default as if you had picked it in your sound settings, so a headset you plug in later no longer becomes the default by itself. If you unplug that input while Spectral is on, the virtual mic can become the default again. Picking an input in your sound settings fixes either one.
- Channel handling is validated for mono and stereo inputs only; the multi-channel path described above is untested. Bluetooth microphones work — validated with AirPods Pro 2 — but no other Bluetooth device or codec has been tried.
- WirePlumber 0.4, which Ubuntu 24.04 ships, can switch a Bluetooth headset back to its music profile while Spectral is idle. The headset's microphone then disappears, and Spectral turns off after 30 seconds without it. Choosing the headset's call profile in your sound settings before you turn the virtual mic on should prevent this.
- Voice-test recordings are not restored in the UI after relaunching the GUI.
- The virtual mic does not come back by itself after you log in. Nothing installs a startup service, so open Spectral or run `spectral enable` once you are logged in — from your desktop's autostart, if you want it to happen on its own.

## Reporting a bug

Issues go to [GitHub](https://github.com/mmclinton/spectral/issues). A useful report includes:

- your distribution, and how you installed Spectral;
- your PipeWire and WirePlumber versions (`pipewire --version`, `wireplumber --version`);
- the input device involved;
- the diagnostic text, from the error itself or from "Copy diagnostic text" at the bottom of Help;
- the daemon log ([where to find it](#something-failed-and-i-want-to-know-why)).
