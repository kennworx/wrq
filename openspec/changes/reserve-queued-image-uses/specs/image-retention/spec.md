## ADDED Requirements

### Requirement: Register prospective image sweep candidates against queue intake

The combined service SHALL resolve live container job image uses outside admission before reserving a prospective candidate by image ID. Missing or unresolved references SHALL block that reservation. A queue view taken before a later intake SHALL NOT authorize a reservation. Intake with unresolved references SHALL retry while a prospective reservation is unsettled, including after restart. Only a definitive outcome or proof no removal was issued SHALL release it. This boundary SHALL NOT change existing sweep eligibility or authorize any new deletion; it SHALL NOT be exposed by split runners.

#### Scenario: Intake arrives after a candidate was reserved

- **WHEN** the new intake cannot rule out use of the reserved image
- **THEN** it is not accepted while settlement remains unresolved

#### Scenario: A CPU-blocked job has not started image preparation

- **WHEN** its build or service image resolves to a candidate ID
- **THEN** the prospective reservation is refused without consulting historical image-use rows
