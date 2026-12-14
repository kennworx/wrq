## Design

Use the existing clean-history filter. Retain median estimates for ordinary settled tests members without live readings. Overbooked members count at least their burst even after settling; compare summed member demand with busy CPU (take the larger), then add reservations for starts that might not show in the load window yet. The lent pool uses its own brake and settling, while a large staged borrower must also pass the tests pool's checks before running on its CPUs.
