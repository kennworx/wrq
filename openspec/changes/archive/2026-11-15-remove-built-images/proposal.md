## Why

Container jobs leave their built images on the host after their attempts end (#83).

## What changes

Label service builds, record their exact image IDs before start, and remove recorded images
after cleanup or in the orphan sweep. Leave unrecorded labelled images in place and report them.

## Non-goals

Removing base images, images built by another job, or ambiguous images automatically.
