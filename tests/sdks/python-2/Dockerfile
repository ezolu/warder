# The same application as for version 3, with brotli, which the SDK then uses.
FROM python:3.14.10-slim-trixie@sha256:f57c4c23b985d95deea5bc5249e2f9c8a512b4cc9d5d3fd31900cbd2f5f0a604
WORKDIR /app
COPY python-2/requirements.txt .
RUN pip install --no-cache-dir --disable-pip-version-check --root-user-action=ignore -r requirements.txt
COPY python-3/app.py .
CMD ["python", "app.py"]
