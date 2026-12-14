# Serve per-job client cancel on the private listener

Move only the generated `clientCancel` operation to the opt-in private listener alongside the unchanged legacy endpoint (#1850). This change does not move public traffic or mount other controls.
