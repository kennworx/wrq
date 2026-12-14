## ADDED Requirements

### Requirement: Linux service thread names

The service SHALL name its threads by role for Linux process tools. Names SHALL fit in 15 bytes.

#### Scenario: Inspecting the serving process

- **WHEN** the service is serving HTTP on Linux
- **THEN** Linux process tools distinguish its service loop, HTTP request handlers and HTTP connection threads by their names
