#!/bin/sh
# A completed checkpoint is removed while tlx widens its layout. The next
# completion line deliberately precedes publication: the log alone is unsafe.
mkdir -p state/scratch/checkpoint
printf first > state/scratch/checkpoint/queue
printf manifest-first > state/scratch/checkpoint/MANIFEST
echo 'Checkpointing completed.'
sleep 0.4
rm -r state/scratch/checkpoint
echo 'Restarting to widen the state layout'
sleep 0.8
echo 'Checkpointing completed.'
sleep 0.3
mkdir -p state/scratch/checkpoint.tmp
printf second > state/scratch/checkpoint.tmp/queue
printf manifest-second > state/scratch/checkpoint.tmp/MANIFEST
mv state/scratch/checkpoint.tmp state/scratch/checkpoint
exec sleep 5
