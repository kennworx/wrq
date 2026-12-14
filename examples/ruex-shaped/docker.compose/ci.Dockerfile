FROM mirror.gcr.io/library/postgres:17-alpine
WORKDIR /work
COPY job.sh /work/job.sh
