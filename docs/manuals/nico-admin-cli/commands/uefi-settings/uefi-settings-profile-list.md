# `nico-admin-cli uefi-settings profile list`

*[Hardware commands](../../hardware.md) › [uefi-settings](./uefi-settings.md) › [profile](./uefi-settings-profile.md) › **list***

## NAME

nico-admin-cli-uefi-settings-profile-list - List the stored UEFI
settings profiles

## SYNOPSIS

```text
nico-admin-cli uefi-settings profile list [--hardware-class]
[-h|--help]
```

## DESCRIPTION

List the stored UEFI settings profiles

## OPTIONS

`--hardware-class <HARDWARE_CLASS>`

List only the profiles supporting this hardware class

`-h, --help`

Print help (see a summary with '-h')

## Examples

```sh
nico-admin-cli uefi-settings profile list
nico-admin-cli uefi-settings profile list --hardware-class lenovo_thinksystem-sr680a-v3
```

---

**Related:** [Hardware commands](../../hardware.md) · [CLI reference index](../../README.md)
