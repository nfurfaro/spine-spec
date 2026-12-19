FROM node:20-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates git build-essential z3 unzip \
 && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 q 2>/dev/null || usermod -l q -d /home/q -m node
RUN npm install -g @informalsystems/quint@0.35.0
USER q
WORKDIR /home/q
RUN quint --version && quint veil install && quint veil status
