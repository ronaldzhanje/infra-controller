# `nico-admin-cli uefi-settings profile create`

*[Hardware commands](../../hardware.md) › [uefi-settings](./uefi-settings.md) › [profile](./uefi-settings-profile.md) › **create***

## NAME

nico-admin-cli-uefi-settings-profile-create - Store a UEFI settings
profile

## SYNOPSIS

```text
nico-admin-cli uefi-settings profile create <--hardware-class>
[--set] [--file] [-h|--help] <NAME>
```

## DESCRIPTION

Store a UEFI settings profile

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

`-h, --help`

Print help (see a summary with '-h')

`<NAME>`

Name of the profile: lowercase letters, digits and '-'

## Examples

```sh
nico-admin-cli uefi-settings profile create numa-2-zones --hardware-class lenovo_thinksystem-sr680a-v3 --set numa_zones_per_socket=2
nico-admin-cli uefi-settings profile create egm-off --hardware-class nvidia_gb200-nvl --file ./egm-off.json
```

---

**Related:** [Hardware commands](../../hardware.md) · [CLI reference index](../../README.md)
