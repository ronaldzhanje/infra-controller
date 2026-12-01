# `nico-admin-cli uefi-settings profile delete`

*[Hardware commands](../../hardware.md) › [uefi-settings](./uefi-settings.md) › [profile](./uefi-settings-profile.md) › **delete***

## NAME

nico-admin-cli-uefi-settings-profile-delete - Remove a UEFI settings
profile

## SYNOPSIS

```text
nico-admin-cli uefi-settings profile delete
[--if-version-match] [-h|--help] <NAME>
```

## DESCRIPTION

Remove a UEFI settings profile

## OPTIONS

`--if-version-match <IF_VERSION_MATCH>`

Apply only if the stored version still matches this. Omitted applies to
whatever is stored now

`-h, --help`

Print help (see a summary with '-h')

`<NAME>`

Name of the profile

## Examples

```sh
nico-admin-cli uefi-settings profile delete numa-2-zones
nico-admin-cli uefi-settings profile delete numa-2-zones --if-version-match V7-T1789080000000000
```

---

**Related:** [Hardware commands](../../hardware.md) · [CLI reference index](../../README.md)
