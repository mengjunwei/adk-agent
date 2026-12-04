# adk-agent

[![ci](https://github.com/mengjunwei/adk-agent/actions/workflows/ci.yml/badge.svg)](https://github.com/mengjunwei/adk-agent/actions/workflows/ci.yml)

多端智能体平台（桌面 App / 浏览器 / Linux 服务器集群同源）。

## 构建

    cargo build                # 全 workspace
    cargo test --workspace     # 测试

## 本地三绿

    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

设计文档：docs/superpowers/specs/2026-11-22-adk-agent-design.md
