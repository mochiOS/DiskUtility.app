# Disk Utility

Native AppCore / ViewKit disk, partition and mounted-volume inspection. The
960 × 640 initial window, omochi controls, VK Symbols and application icon are
preserved. Inspection is read-only; Mount/Unmount, Partition and Erase remain
disabled.

## Linux preview

`mmake preview-disk-utility` opens the app; `mmake ui` includes it in the catalogue.
Linux continues to use explicitly labelled sample disks and never enumerates,
opens, mounts or modifies host disks. Set `MOCHIOS_PREVIEW_DISK_UTILITY_DEMO=0` to
check the unsupported-connection/error state. Preview and live results use the
same tree/detail components. Below 700px, list and details remain separate views
with a Disks back button.
Refresh remains available at narrow widths; unavailable storage actions can
overflow into the standard action menu. The preview/sample notice remains
visible in a measured footer instead of a fixed rectangle.

- [Volume inspection and verification](docs/inspection.md)
