# MeshDesk plugins

- `endpoint-health/`: Endpoint health. Checks that a host and port answer, and gates a terminal start on it.

Conventions:

- One top-level folder per plugin, each with its own Cargo workspace.
- Release tags are `<plugin>-v<version>`.
- Each plugin's update feed lives on a fixed release named `<plugin>-feed`.
