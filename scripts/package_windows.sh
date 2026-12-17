#!/bin/bash
# ============================================================================
# WindowsTimeSync Windows 构建脚本
# ============================================================================
#
# 使用方式（在 Git Bash / MSYS2 中运行）:
#   cd WindowsTimeSync/scripts
#   bash package_windows.sh
#
# 输出:
#   dist/WindowsTimeSync.exe            — 最新版本（可直接运行/替换）
#   dist/YYMMDD_WindowsTimeSync.exe     — 带日期存档版本
#
# 分发说明:
#   - 单文件分发，无需额外依赖
#   - 如需替换背景图，将 sky_bg.png/jpg 放到 exe 同目录即可热加载
# ============================================================================

set -euo pipefail

# ===== 路径配置 =====
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"   # 项目根目录（含 Cargo.toml）

BINARY_NAME="WindowsTimeSync"
VERSION=$(grep '^version' "$PROJECT_ROOT/Cargo.toml" | head -1 | sed 's/.*= *"\(.*\)".*/\1/')
DATE_PREFIX=$(date +%y%m%d)

# 动态获取 target 目录（支持 CARGO_TARGET_DIR 自定义路径）
TARGET_DIR=$(cargo metadata --no-deps --format-version 1 \
    --manifest-path "$PROJECT_ROOT/Cargo.toml" 2>/dev/null \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' \
    | sed 's/\\\\/\//g')
TARGET_DIR="${TARGET_DIR:-$PROJECT_ROOT/target}"
BUILD_DIR="$TARGET_DIR/release"
DIST_DIR="$PROJECT_ROOT/dist"

# ===== 颜色输出 =====
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
NC='\033[0m'

info()    { echo -e "${CYAN}[INFO]${NC} $1"; }
success() { echo -e "${GREEN}[  OK]${NC} $1"; }
warn()    { echo -e "${YELLOW}[WARN]${NC} $1"; }
error()   { echo -e "${RED}[FAIL]${NC} $1"; exit 1; }

echo ""
echo "╔══════════════════════════════════════════════════════════════╗"
echo "║         WindowsTimeSync  构建工具  v${VERSION}            ║"
echo "╚══════════════════════════════════════════════════════════════╝"
echo ""

# ===== [1/3] 环境检查 =====
info "[1/3] 检查构建环境..."

if ! command -v cargo &>/dev/null; then
    error "未找到 cargo，请先安装 Rust: https://rustup.rs"
fi

RUST_VER=$(rustc --version)
success "Rust      : $RUST_VER"
success "项目根目录: $PROJECT_ROOT"
success "构建输出  : $BUILD_DIR"

mkdir -p "$DIST_DIR"
success "发布目录  : $DIST_DIR"

# ===== [2/3] 编译 release =====
info "[2/3] 编译 release 版本..."

EXE_NAME="${BINARY_NAME}.exe"
OUTPUT_DATED="${DATE_PREFIX}_${BINARY_NAME}.exe"
OUTPUT_LATEST="${BINARY_NAME}.exe"

cargo build --release \
    --manifest-path "$PROJECT_ROOT/Cargo.toml"

if [ ! -f "$BUILD_DIR/$EXE_NAME" ]; then
    error "编译失败：找不到 $BUILD_DIR/$EXE_NAME"
fi

BINARY_SIZE=$(du -sh "$BUILD_DIR/$EXE_NAME" | cut -f1)
success "编译完成！大小: ${BINARY_SIZE}"

# ===== [3/3] 复制到 dist =====
info "[3/3] 复制到发布目录..."

cp "$BUILD_DIR/$EXE_NAME" "$DIST_DIR/$OUTPUT_DATED"
cp "$BUILD_DIR/$EXE_NAME" "$DIST_DIR/$OUTPUT_LATEST"

success "带日期版: dist/$OUTPUT_DATED"
success "最新版  : dist/$OUTPUT_LATEST"

echo ""
echo "╔══════════════════════════════════════════════════════════════╗"
echo "║                     ✅ 构建完成!                             ║"
echo "╚══════════════════════════════════════════════════════════════╝"
echo ""
info "版本      : v${VERSION}"
info "文件大小  : ${BINARY_SIZE}"
info "发布目录  : $DIST_DIR"
echo ""
