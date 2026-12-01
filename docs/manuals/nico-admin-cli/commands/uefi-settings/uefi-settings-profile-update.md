# `nico-admin-cli uefi-settings profile update`

*[Hardware commands](../../hardware.md) › [uefi-settings](./uefi-settings.md) › [profile](./uefi-settings-profile.md) › **update***

## NAME

nico-admin-cli-uefi-settings-profile-update - Replace the hardware
classes and settings of a UEFI settings profile

## SYNOPSIS

```text
nico-admin-cli uefi-settings profile update <--hardware-class>
[--set] [--file] [--if-version-match]
[-h|--help] <NAME>
```

## DESCRIPTION

Replace the hardware classes and settings of a UEFI settings profile

## OPTIONS

`--hardware-class <HARDWARE_CLASS>`

A hardware class the profile supports. Repeatable. Each must be a class
exploration records, with a baseline that sets every attribute the
profile changes

`--set <NAME=VALUE>`

One common setting of the profile: numa_zones_per_socket=`<zones>` or
grace_egm=`<true|false>`. Repeatable. true and false are sent as
booleans, an integer as a number, anything else as a string. Exactly one
of --set and --file is required

`--file <PATH>`

JSON file holding one object of common setting name to value. Exactly
one of --set and --file is required

`--if-version-match <IF_VERSION_MATCH>`

Apply only if the stored version still matches this. Omitted applies to
whatever is stored now

`-h, --help`

Print help (see a summary with '-h')

`<NAME>`

Name of the profile

## Examples

```sh
nico-admin-cli uefi-settings profile update numa-2-zones --hardware-class lenovo_thinksystem-sr680a-v3 --hardware-class dell-inc_poweredge-r750 --set numa_zones_per_socket=2
nico-admin-cli uefi-settings profile update numa-2-zones --hardware-class lenovo_thinksystem-sr680a-v3 --set numa_zones_per_socket=2 --if-version-match V7-T1789080000000000
```

---

**Related:** [Hardware commands](../../hardware.md) · [CLI reference index](../../README.md)
