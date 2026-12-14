## Decisions

- Use the coordinator's live job records to fail closed before requesting a preview. A declared base image only determines the main service's image; the other Compose references and Forgejo workflow images are not recorded.
- Run inventory on a separate thread, locally or through a read-only RPC to the selected pool runner. The preview describes a point in time and does not fence intake.
- Refuse apply locally in the client and at the coordinator boundary. A CLI timeout does not prove daemon completion, and separate coordinators sharing an engine have separate live job records. #1156 covers those two requirements.
