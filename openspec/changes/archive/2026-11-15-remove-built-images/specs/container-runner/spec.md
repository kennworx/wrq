## ADDED Requirements

### Requirement: Retain ambiguous built-image candidates
The runner SHALL remove only image IDs recorded for a job's builds before its containers start.
Unrecorded labelled images SHALL be left in place and reported with their job and image IDs.

#### Scenario: A build is interrupted before recording its images
- **WHEN** the sweep sees an unrecorded labelled image
- **THEN** it records the image as ambiguous and leaves it in place
