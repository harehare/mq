#!/usr/bin/env bash

set -e

# mq installation script

readonly MQ_REPO="harehare/mq"
readonly MQ_BIN_DIR="${MQ_HOME:-${XDG_DATA_HOME:-$HOME/.local}/bin}"

# Installation options
readonly AVAILABLE_TOOLS=(mq mq-dbg mq-lsp mq-check mq-crawl mq-fmt)
SELECTED_TOOLS=(mq)
SELECT_INTERACTIVE=false

TOOLS_EXPLICIT=false

# One-line description of a tool (no associative arrays, macOS ships bash 3.2)
tool_description() {
    case "$1" in
        mq) echo "Markdown query tool" ;;
        mq-dbg) echo "Debugger for mq queries" ;;
        mq-lsp) echo "Language server" ;;
        mq-check) echo "Type checker" ;;
        mq-crawl) echo "Web crawler" ;;
        mq-fmt) echo "Formatter" ;;
    esac
}

# Colors for output
readonly RED='\033[0;31m'
readonly GREEN='\033[0;32m'
readonly YELLOW='\033[1;33m'
readonly BLUE='\033[0;34m'
readonly PURPLE='\033[0;35m'
readonly CYAN='\033[0;36m'
readonly BOLD='\033[1m'
readonly NC='\033[0m' # No Color

# Utility functions
log() {
    echo -e "${GREEN}ℹ${NC}  $*" >&2
}

warn() {
    echo -e "${YELLOW}⚠${NC}  $*" >&2
}

error() {
    echo -e "${RED}✗${NC}  $*" >&2
    exit 1
}

# Display the mq logo
show_logo() {
    cat << 'EOF'

    ███╗   ███╗  ██████╗
    ████╗ ████║ ██╔═══██╗
    ██╔████╔██║ ██║   ██║
    ██║╚██╔╝██║ ██║▄▄ ██║
    ██║ ╚═╝ ██║ ╚██████╔╝
    ╚═╝     ╚═╝  ╚══▀▀═╝

EOF
    echo -e "${BOLD}${CYAN}     Markdown Query Language${NC}"
    echo -e "${BLUE}   mq is a command-line tool that processes${NC}"
    echo -e "${BLUE}     Markdown using a syntax similar to jq${NC}"
    echo ""
    echo -e "${PURPLE}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo ""
}

# Detect the operating system
detect_os() {
    case "$(uname -s)" in
        Linux*)
            echo "linux"
            ;;
        Darwin*)
            echo "darwin"
            ;;
        CYGWIN*|MINGW*|MSYS*)
            echo "windows"
            ;;
        *)
            error "Unsupported operating system: $(uname -s)"
            ;;
    esac
}

# Detect the architecture
detect_arch() {
    case "$(uname -m)" in
        x86_64|amd64)
            echo "x86_64"
            ;;
        aarch64|arm64)
            echo "aarch64"
            ;;
        *)
            error "Unsupported architecture: $(uname -m)"
            ;;
    esac
}

# Get the latest release version from GitHub
get_latest_version() {
    local version
    version=$(curl -s "https://api.github.com/repos/$MQ_REPO/releases/latest" | grep '"tag_name":' | sed -E 's/.*"([^"]+)".*/\1/')

    if [[ -z "$version" ]]; then
        error "Failed to get the latest version"
    fi

    echo "$version"
}

# Construct the download URL for the binary
get_download_url() {
    local version="$1"
    local os="$2"
    local arch="$3"
    local ext=""

    if [[ "$os" == "windows" ]]; then
        ext=".exe"
        target="${arch}-pc-windows-msvc"
    elif [[ "$os" == "darwin" ]]; then
        target="${arch}-apple-darwin"
    else
        target="${arch}-unknown-linux-gnu"
    fi

    echo "https://github.com/$MQ_REPO/releases/download/$version/mq-${target}${ext}"
}

# Verify the GitHub attestation of the checksums file when gh is installed and signed in
verify_checksums_attestation() {
    local checksums_file="$1"
    local version="$2"

    if ! command -v gh &> /dev/null; then
        log "gh not found, skipping attestation verification (checksum only)"
        return 0
    fi
    if ! gh auth status &> /dev/null; then
        log "gh is not signed in, skipping attestation verification (checksum only)"
        return 0
    fi

    log "Verifying attestation of checksums file..."
    if gh attestation verify "$checksums_file" --repo "$MQ_REPO" \
        --cert-identity "https://github.com/$MQ_REPO/.github/workflows/release.yml@refs/tags/$version" > /dev/null 2>&1; then
        log "✓ Attestation verification successful"
        return 0
    fi
    if [[ "${MQ_ALLOW_UNATTESTED:-}" == "1" ]]; then
        warn "Attestation verification failed, continuing because MQ_ALLOW_UNATTESTED=1"
        return 0
    fi
    return 1
}

# Download checksums file
download_checksums() {
    local version="$1"
    local checksums_url="https://github.com/$MQ_REPO/releases/download/$version/checksums.txt"
    local checksums_file
    checksums_file=$(mktemp)

    log "Downloading checksums file..."
    if ! curl -L --progress-bar "$checksums_url" -o "$checksums_file"; then
        warn "Failed to download checksums file, skipping verification"
        return 1
    fi

    verify_checksums_attestation "$checksums_file" "$version" || {
        rm -f "$checksums_file"
        error "Attestation verification failed for checksums file, aborting installation. Set MQ_ALLOW_UNATTESTED=1 only for releases published before attestation"
    }

    echo "$checksums_file"
}

# Verify binary checksum
verify_checksum() {
    local binary_file="$1"
    local checksums_file="$2"
    local binary_name="$3"

    if [[ ! -f "$checksums_file" ]]; then
        warn "Checksums file not available"
        return 1
    fi

    log "Verifying checksum for $binary_name..."

    # Calculate the SHA256 of the downloaded binary
    local calculated_checksum
    if command -v sha256sum &> /dev/null; then
        calculated_checksum=$(sha256sum "$binary_file" | cut -d' ' -f1)
    elif command -v shasum &> /dev/null; then
        calculated_checksum=$(shasum -a 256 "$binary_file" | cut -d' ' -f1)
    else
        warn "No SHA256 utility found"
        return 1
    fi

    # checksums.txt lines are "<sha256>  <artifact dir>/<file name>". Compare the
    # file name literally, not as a pattern.
    local expected_checksum
    expected_checksum=$(awk -v name="$binary_name" '{ f = $2; sub(/^\*/, "", f); n = split(f, p, "/"); if (p[n] == name) { print $1; exit } }' "$checksums_file")

    if [[ -z "$expected_checksum" ]]; then
        warn "No checksum found for $binary_name"
        return 1
    fi

    # Compare checksums
    if [[ "$calculated_checksum" == "$expected_checksum" ]]; then
        log "✓ Checksum verification successful"
        return 0
    else
        echo -e "${RED}✗${NC}  Checksum verification failed" >&2
        echo -e "${RED}Expected: $expected_checksum${NC}" >&2
        echo -e "${RED}Got:      $calculated_checksum${NC}" >&2
        return 1
    fi
}

# Download and install a tool from the release
install_tool() {
    local tool="$1"
    local version="$2"
    local os="$3"
    local arch="$4"
    local binary_name="$tool"
    local ext=""
    local target=""

    if [[ "$os" == "windows" ]]; then
        ext=".exe"
        binary_name="${tool}.exe"
        target="${arch}-pc-windows-msvc"
    elif [[ "$os" == "darwin" ]]; then
        target="${arch}-apple-darwin"
    else
        target="${arch}-unknown-linux-gnu"
    fi

    local release_binary_name="${tool}-${target}${ext}"
    local download_url="https://github.com/$MQ_REPO/releases/download/$version/$release_binary_name"

    log "Downloading $tool $version for $os/$arch..."
    log "Download URL: $download_url"

    local checksums_file
    checksums_file=$(download_checksums "$version")

    mkdir -p "$MQ_BIN_DIR"

    local temp_file
    temp_file=$(mktemp)

    if ! curl -fL --progress-bar "$download_url" -o "$temp_file"; then
        rm -f "$temp_file" "$checksums_file"
        error "Failed to download $tool binary"
    fi

    if [[ -n "$checksums_file" && -f "$checksums_file" ]]; then
        if ! verify_checksum "$temp_file" "$checksums_file" "$release_binary_name"; then
            rm -f "$checksums_file" "$temp_file"
            error "Checksum verification failed for $tool, aborting installation"
        fi
        rm -f "$checksums_file"
    else
        rm -f "$temp_file"
        error "Checksums file not available for $tool verification"
    fi

    mv "$temp_file" "$MQ_BIN_DIR/$binary_name"
    chmod +x "$MQ_BIN_DIR/$binary_name"

    log "$tool installed successfully to $MQ_BIN_DIR/$binary_name"
}

# Whether a tool is in the selection
is_selected() {
    local tool="$1" t
    for t in "${SELECTED_TOOLS[@]}"; do
        [[ "$t" == "$tool" ]] && return 0
    done
    return 1
}

# Add a tool to the selection after validating it
select_tool() {
    local tool="$1" t
    for t in "${AVAILABLE_TOOLS[@]}"; do
        if [[ "$t" == "$tool" ]]; then
            is_selected "$tool" || SELECTED_TOOLS+=("$tool")
            return 0
        fi
    done
    error "Unknown tool: $tool (available: ${AVAILABLE_TOOLS[*]})"
}

# Parse a comma-separated tool list
select_tools_from_list() {
    local list="$1" tool
    if [[ "$TOOLS_EXPLICIT" != "true" ]]; then
        TOOLS_EXPLICIT=true
        SELECTED_TOOLS=()
    fi
    local -a items
    IFS=',' read -r -a items <<< "$list"
    for tool in "${items[@]}"; do
        tool="${tool// /}"
        [[ -n "$tool" ]] && select_tool "$tool"
    done
}

# Draw the selection menu. $1 is the cursor index.
draw_menu() {
    local cursor="$1" i=0 tool box pointer name desc
    for tool in "${AVAILABLE_TOOLS[@]}"; do
        if is_selected "$tool"; then
            box="${GREEN}◉${NC}"
        else
            box="${BLUE}○${NC}"
        fi
        name=$(printf '%-9s' "$tool")
        desc="${BLUE}$(tool_description "$tool")${NC}"
        if [[ $i -eq $cursor ]]; then
            pointer="${CYAN}❯${NC}"
            name="${BOLD}${CYAN}${name}${NC}"
        else
            pointer=" "
        fi
        echo -e "\033[2K  $pointer $box $name $desc" > /dev/tty
        i=$((i + 1))
    done
}

# Choose tools with the keyboard. Reads from the terminal so it works with `curl | bash`.
prompt_tools() {
    if ! { : < /dev/tty; } 2> /dev/null; then
        warn "No terminal available for --select, installing: ${SELECTED_TOOLS[*]}"
        return 0
    fi

    local count=${#AVAILABLE_TOOLS[@]} cursor=0 key rest tool
    local saved_stty
    saved_stty=$(stty -g < /dev/tty)
    restore_tty() {
        stty "$saved_stty" < /dev/tty
        printf '\033[?25h' > /dev/tty
    }
    trap 'restore_tty' EXIT
    trap 'restore_tty; echo "" > /dev/tty; exit 130' INT TERM

    echo "" > /dev/tty
    echo -e "${BOLD}Select tools to install${NC} ${BLUE}(up/down: move, space: toggle, a: all, enter: confirm)${NC}" > /dev/tty
    printf '\033[?25l' > /dev/tty
    draw_menu "$cursor"

    while true; do
        IFS= read -rsn1 key < /dev/tty || break
        case "$key" in
            $'\033')
                rest=""
                IFS= read -rsn2 -t 1 rest < /dev/tty || true
                case "$rest" in
                    '[A') cursor=$(( (cursor + count - 1) % count )) ;;
                    '[B') cursor=$(( (cursor + 1) % count )) ;;
                esac
                ;;
            k) cursor=$(( (cursor + count - 1) % count )) ;;
            j) cursor=$(( (cursor + 1) % count )) ;;
            ' ')
                tool="${AVAILABLE_TOOLS[$cursor]}"
                if is_selected "$tool"; then
                    local -a kept=()
                    local t
                    for t in "${SELECTED_TOOLS[@]}"; do
                        [[ "$t" != "$tool" ]] && kept+=("$t")
                    done
                    SELECTED_TOOLS=("${kept[@]}")
                else
                    SELECTED_TOOLS+=("$tool")
                fi
                ;;
            a|A) SELECTED_TOOLS=("${AVAILABLE_TOOLS[@]}") ;;
            '') # Enter
                if [[ ${#SELECTED_TOOLS[@]} -eq 0 ]]; then
                    continue
                fi
                break
                ;;
        esac
        printf '\033[%dA' "$count" > /dev/tty
        draw_menu "$cursor"
    done

    restore_tty
    trap - EXIT INT TERM
    echo "" > /dev/tty

    # Keep install order stable regardless of toggle order
    local -a ordered=()
    for tool in "${AVAILABLE_TOOLS[@]}"; do
        is_selected "$tool" && ordered+=("$tool")
    done
    SELECTED_TOOLS=("${ordered[@]}")
}

# Add mq to PATH by updating shell profile
update_shell_profile() {
    local shell_profile=""
    local shell_name
    shell_name=$(basename "$SHELL")

    case "$shell_name" in
        bash)
            if [[ -f "$HOME/.bashrc" ]]; then
                shell_profile="$HOME/.bashrc"
            elif [[ -f "$HOME/.bash_profile" ]]; then
                shell_profile="$HOME/.bash_profile"
            fi
            ;;
        zsh)
            if [[ -f "$HOME/.zshrc" ]]; then
                shell_profile="$HOME/.zshrc"
            fi
            ;;
        fish)
            if [[ -d "$HOME/.config/fish" ]]; then
                shell_profile="$HOME/.config/fish/config.fish"
                mkdir -p "$(dirname "$shell_profile")"
            fi
            ;;
    esac

    if [[ -n "$shell_profile" ]]; then
        local path_export
        if [[ "$shell_name" == "fish" ]]; then
            path_export="set -gx PATH \$PATH $MQ_BIN_DIR"
        else
            path_export="export PATH=\"\$PATH:$MQ_BIN_DIR\""
        fi

        if ! grep -q "$MQ_BIN_DIR" "$shell_profile" 2>/dev/null; then
            echo "" >> "$shell_profile"
            echo "# Added by mq installer" >> "$shell_profile"
            echo "$path_export" >> "$shell_profile"
            log "Added $MQ_BIN_DIR to PATH in $shell_profile"
        else
            warn "$MQ_BIN_DIR already exists in $shell_profile"
        fi
    else
        warn "Could not detect shell profile to update"
        warn "Please manually add $MQ_BIN_DIR to your PATH"
    fi
}

# Verify installation
verify_installation() {
    local tool
    for tool in "${SELECTED_TOOLS[@]}"; do
        if [[ -x "$MQ_BIN_DIR/$tool" ]] || [[ -x "$MQ_BIN_DIR/$tool.exe" ]]; then
            log "✓ $tool installation verified"
        else
            error "$tool installation verification failed"
        fi
    done
    log "Installation verification successful!"
}

# Show post-installation instructions
show_post_install() {
    local installed_tools="${SELECTED_TOOLS[*]}"
    installed_tools="${installed_tools// /, }"

    echo ""
    echo -e "${PURPLE}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo -e "${BOLD}${GREEN}✨ $installed_tools installed successfully! ✨${NC}"
    echo -e "${PURPLE}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo ""
    echo -e "${BOLD}${CYAN}🚀 Getting Started:${NC}"
    echo ""
    echo -e "  ${YELLOW}1.${NC} Restart your terminal or run:"
    echo -e "     ${CYAN}source ~/.bashrc${NC} ${BLUE}(or your shell's profile)${NC}"
    echo ""
    echo -e "  ${YELLOW}2.${NC} Verify the installation:"
    local tool
    for tool in "${SELECTED_TOOLS[@]}"; do
        echo -e "     ${CYAN}$tool --version${NC}"
    done
    echo ""
    echo -e "  ${YELLOW}3.${NC} Get help:"
    echo -e "     ${CYAN}${SELECTED_TOOLS[0]} --help${NC}"
    echo ""
    echo -e "${BOLD}${CYAN}⚡ Quick Examples:${NC}"
    echo -e "  ${GREEN}▶${NC} ${CYAN}echo '# Hello World' | mq '.h'${NC}"
    echo -e "  ${GREEN}▶${NC} ${CYAN}mq 'select(.code.lang == \"rust\")' README.md${NC}"
    if is_selected mq-dbg; then
        echo ""
        echo -e "${BOLD}${CYAN}🐛 Debug Mode:${NC}"
        echo -e "  ${GREEN}▶${NC} Use ${CYAN}mq-dbg${NC} for debugging with additional output"
    fi
    echo ""
    echo -e "${BOLD}${CYAN}📚 Learn More:${NC}"
    echo -e "  ${GREEN}▶${NC} Documentation: ${BLUE}https://mqlang.org/${NC}"
    echo -e "  ${GREEN}▶${NC} Repository:    ${BLUE}https://github.com/$MQ_REPO${NC}"
    echo ""
    echo -e "${PURPLE}━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━${NC}"
    echo ""
}

# Main installation function
main() {
    show_logo

    # Check if curl is available
    if ! command -v curl &> /dev/null; then
        error "curl is required but not installed"
    fi

    # Detect system
    local os arch version
    os=$(detect_os)
    arch=$(detect_arch)

    log "Detected system: $os/$arch"

    # Get latest version
    version=$(get_latest_version)
    log "Latest version: $version"

    if [[ "$SELECT_INTERACTIVE" == "true" ]]; then
        prompt_tools
    fi

    local tool
    for tool in "${SELECTED_TOOLS[@]}"; do
        install_tool "$tool" "$version" "$os" "$arch"
    done

    # Update shell profile
    update_shell_profile

    # Verify installation
    verify_installation

    # Show post-installation instructions
    show_post_install
}

# Handle script arguments
while [[ $# -gt 0 ]]; do
    case $1 in
        --help|-h)
            echo "mq installation script"
            echo ""
            echo "Usage: $0 [options]"
            echo ""
            echo "Options:"
            echo "  --help, -h        Show this help message"
            echo "  --version, -v     Show version and exit"
            echo "  --tools LIST      Comma-separated tools to install, replaces the default (default: mq)"
            echo "  --all             Install all tools"
            echo "  --select          Choose tools with the keyboard (mq preselected)"
            echo "  --with-debug      Also install mq-dbg (same as adding it to --tools)"
            echo ""
            echo "Tools: ${AVAILABLE_TOOLS[*]}"
            exit 0
            ;;
        --version|-v)
            echo "mq installer v1.0.0"
            exit 0
            ;;
        --tools)
            [[ -n "${2:-}" ]] || error "--tools requires a value"
            select_tools_from_list "$2"
            shift
            ;;
        --tools=*)
            select_tools_from_list "${1#--tools=}"
            ;;
        --all)
            TOOLS_EXPLICIT=true
            SELECTED_TOOLS=("${AVAILABLE_TOOLS[@]}")
            ;;
        --select)
            SELECT_INTERACTIVE=true
            ;;
        --with-debug)
            select_tool mq-dbg
            ;;
        *)
            error "Unknown option: $1"
            ;;
    esac
    shift
done

# Check if we're running in a supported environment
if [[ -z "${BASH_VERSION:-}" ]]; then
    error "This installer requires bash"
fi

# Run the main installation
main "$@"
