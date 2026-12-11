FROM golang:1.27.5-trixie@sha256:523e75d7317f946a01ec5c2be132f9b54a7440a23c82cc1c05410652921e8001
WORKDIR /app
COPY go/go.mod go/go.sum ./
RUN go mod download
COPY go/*.go go/run.sh ./
RUN go build -o shop .
# A snippet is built when the application starts, without the network.
ENV GOPROXY=off
CMD ["sh", "run.sh"]
