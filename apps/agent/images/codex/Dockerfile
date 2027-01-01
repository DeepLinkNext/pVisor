FROM node:22-alpine
RUN npm install -g --no-audit --no-fund @openai/codex@0.164.0 && codex --version
RUN apk add --no-cache git python3 bash ripgrep
ENTRYPOINT ["codex"]
