SHELL := /bin/bash
.DEFAULT_GOAL := help

VERSION_BASE := 0.1.0
STAGE := prototype
BRANCH=$(shell git rev-parse --abbrev-ref HEAD 2>/dev/null || echo "unknown")
BUILD_NUM = $(shell git rev-list --count HEAD 2>/dev/null || echo "0")

.PHONY: setup-rust setup doctor-build test-host test-qemu test-boot test
.PHONY: help show-config version stat clean check build run boot shell debug debug-server
.PHONY: snapshot watch gdb doctor validate-config all all_start_info kernel configure fmt
.PHONY: apply_features apply_features_la revert_features flush_img export rv_user_mode_bin
.PHONY: rv_check rv_elf_info rv_obj_dump rv_pc_watch rv_symbol_at
.PHONY: kernel-rv kernel-rv-best kernel-rv-pre kernel-rv-final kernel-rv-final-log
.PHONY: kernel-rv-final-debug kernel-rv-strip-image
.PHONY: rv_pre_run rv_final_run rv_final_run_log rv_final_debug_run
.PHONY: rv_pre_run-gdb rv_final_run-gdb rv_final_run_log-gdb rv_final_debug_run-gdb
.PHONY: rv_qemu_run rv_qemu_run_snapshot
.PHONY: rv_qemu_run_with_log
.PHONY: la_check la2k_check jh7110_check kernel-la2k la2k_raw la2k_uimage la2k_dtb la2k_bootdir la2k_bootscr la2k_image la2k_tftp_prepare la2k_tftp kernel-jh7110 jh7110_uimage jh7110_bootdir vf2_img_latest dd_img_vf2 dd_img_2k1000 la_elf_info la_symbol_at la_pc_watch la_gdb_snapshot
.PHONY: kernel-la kernel-la-best kernel-la-pre kernel-la-final la_pre_run la_final_run la_final_run_log
.PHONY: la_pre_run-gdb la_final_run-gdb la_final_run_log-gdb
.PHONY: la_qemu_run la_qemu_run_snapshot
COLOR_ANSI_RED := \033[31m
COLOR_ANSI_GREEN := \033[32m
COLOR_ANSI_YELLOW := \033[33m
COLOR_ANSI_BLUE := \033[34m
COLOR_ANSI_PURPLE := \033[35m
COLOR_ANSI_CYAN := \033[36m
COLOR_ANSI_WHITE := \033[37m

COLOR_ANSI_CLEAR := \033[0m

VERSION := v$(COLOR_ANSI_GREEN)$(VERSION_BASE)$(COLOR_ANSI_CLEAR)-$(COLOR_ANSI_PURPLE)$(STAGE)$(COLOR_ANSI_CLEAR).$(BUILD_NUM)+$(COLOR_ANSI_YELLOW)$(BRANCH)$(COLOR_ANSI_CLEAR)

user_mode_program_root_dir = ../wateros_user_mode_program

common_dependencies = $(shell find . -name "*.rs") \
					  $(shell find . -name "*.ld")  \
					  $(shell find . -name "*.S") \
					  $(shell find . -name "*.toml")

kernel_rv_dependencies = $(common_dependencies)

COMMA := ,
empty :=
space := $(empty) $(empty)

# 传递给 user/ 镜像构建器的附加裸文件系统镜像（逗号分隔）。
FILESYSTEM_IMAGES ?=
FILESYSTEM_TYPES ?=
FILESYSTEM_IMAGES_ABS := $(subst $(COMMA), ,$(foreach image,$(subst $(COMMA), ,$(FILESYSTEM_IMAGES)),$(abspath $(image))))
FILESYSTEM_IMAGES_ABS := $(subst $(space),$(COMMA),$(strip $(FILESYSTEM_IMAGES_ABS)))

# ── 操作者可覆盖的默认值 ──────────────────────────────────────────
# 命令行变量优先，例如：make run ARCH=la PROFILE=final SMP=4。
# 执行 `make show-config` 可查看选择内核、镜像后的最终生效值。
ARCH ?= rv
PROFILE ?= pre
CONFIG_KEY := $(ARCH)-$(PROFILE)

# 各架构、各镜像 profile 使用的默认根文件系统镜像。PROFILE 只选择镜像和
# 产物名。pre/final 编译同一内核，用户态 /init 按根卷内容选择启动流程。
RV_PRE_IMAGE ?= ./sdcard-rv.img
# 当前工作区 pre/final 共用该基础镜像；比赛镜像可在命令行单独覆盖。
RV_FINAL_IMAGE ?= ./sdcard-rv-pub.img
LA_PRE_IMAGE ?= ./sdcard-la.img
LA_FINAL_IMAGE ?= ./sdcard-la-pub.img
IMAGE_rv_pre = $(RV_PRE_IMAGE)
IMAGE_rv_final = $(RV_FINAL_IMAGE)
IMAGE_la_pre = $(LA_PRE_IMAGE)
IMAGE_la_final = $(LA_FINAL_IMAGE)
SELECTED_IMAGE = $(IMAGE_$(ARCH)_$(PROFILE))

SMP ?= $(if $(WOS_SMP),$(WOS_SMP),8)
# MODE 只选择编译期 operator feature，不传给 QEMU。
MODE ?= $(if $(WATEROS_MODE),$(WATEROS_MODE),auto)
SCRIPT ?= $(WATEROS_OPERATOR_SCRIPT)
GUEST_SHELL ?= $(WATEROS_OPERATOR_SHELL)
WRITE_DISK ?= $(if $(WOS_WRITE_DISK),$(WOS_WRITE_DISK),0)
SNAPSHOT ?= $(if $(WOS_QEMU_SNAPSHOT),$(WOS_QEMU_SNAPSHOT),$(if $(filter 1,$(WRITE_DISK)),0,1))
# SDCARD 用于单次覆盖；WOS_SDCARD 保留为脚本兼容入口。
INITRD ?= $(WOS_INITRD)
SDCARD ?= $(if $(strip $(WOS_SDCARD)),$(WOS_SDCARD),$(SELECTED_IMAGE))
PORT ?= 1234
START_PAUSED ?= 1
FAULTS ?= 0
EXTRA_FEATURES ?=
# EXTRA_FEATURES 含内核 GUI 或用户态图形 ABI 时默认打开 QEMU 图形窗口。
GRAPHICS ?= $(if $(or $(findstring display-demo,$(EXTRA_FEATURES)),$(findstring gui,$(EXTRA_FEATURES)),$(findstring user-graphics,$(EXTRA_FEATURES))),1,0)
GRAPHICS_BACKEND ?= auto
GDB_BUILD ?= 0
GDB_FAULTS ?= $(FAULTS)
GDB_SUFFIX := $(if $(filter 1,$(GDB_BUILD)),-gdb,)
GDB_FAULT_FEATURE := $(if $(filter 1,$(GDB_FAULTS)),$(COMMA)gdb-fault-injection,)
GDB_FEATURE_SUFFIX := $(if $(filter 1,$(GDB_BUILD)),$(COMMA)gdb-debug$(GDB_FAULT_FEATURE),)
EXTRA_FEATURE_SUFFIX := $(if $(strip $(EXTRA_FEATURES)),$(COMMA)$(EXTRA_FEATURES),)
OPERATOR_FEATURE := $(if $(filter shell,$(MODE)),operator-shell,$(if $(filter run,$(MODE)),operator-run,))
OPERATOR_FEATURE_SUFFIX := $(if $(strip $(OPERATOR_FEATURE)),$(COMMA)$(OPERATOR_FEATURE),)
CARGO_PROFILE_ARG := $(if $(filter 1,$(GDB_BUILD)),--profile gdb,--release)
GDB_FRAME_FLAGS := $(if $(filter 1,$(GDB_BUILD)),-C force-frame-pointers=yes,)
GDB_BUILD_ID ?= $(shell git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)-$(shell date +%s)
HEAP_ALLOCATOR_FEATURE ?= heap-tlsf
operator_env = WATEROS_OPERATOR_SHELL="$(GUEST_SHELL)" WATEROS_OPERATOR_SCRIPT="$(SCRIPT)"
cargo_env = $(if $(filter 1,$(GDB_BUILD)),WATEROS_DEBUG_BUILD_ID="$(GDB_BUILD_ID)" WATEROS_DEBUG_FRAME_POINTERS=1 RUSTFLAGS="$(strip $(RUSTFLAGS) $(GDB_FRAME_FLAGS))",)
# Loongson 2K1000 经 U-Boot 在高 cached 段（VSEG=9）执行，不能使用
# LoongArch small code model 的 32 位 PC 相对寻址；此处固定为 large。
# 2K1000 的 LA264 核不支持硬件非对齐访问，关闭默认 `ual`，避免 LLVM
# 为 `starts_with`/字符串比较等优化出 `ld.w` 非对齐内存访问。
la2k_rustflags = $(strip $(RUSTFLAGS) -C code-model=large -C target-feature=-ual)
# 2K1000 关闭 `ual` 后必须连 `core`/`alloc` 一起重编；否则预编译的
# `core::fmt` 仍包含非对齐 `ldx.h`，在 LA264 上触发 ALE。
la2k_build_std_flags = -Z build-std=core,alloc
cargo_build = $(operator_env) $(cargo_env) cargo build

kernel_rv_flag := $(CARGO_PROFILE_ARG) --target riscv64gc-unknown-none-elf \
                  --no-default-features \
                  --features qemu-riscv64-opensbi,$(HEAP_ALLOCATOR_FEATURE)$(EXTRA_FEATURE_SUFFIX)$(OPERATOR_FEATURE_SUFFIX)$(GDB_FEATURE_SUFFIX)
kernel_rv_pre_flag := $(kernel_rv_flag)
kernel_rv_final_flag := $(kernel_rv_flag)
kernel_rv_final_log_flag := $(CARGO_PROFILE_ARG) --target riscv64gc-unknown-none-elf \
                            --no-default-features \
                            --features qemu-riscv64-opensbi,stall-debug,$(HEAP_ALLOCATOR_FEATURE)$(EXTRA_FEATURE_SUFFIX)$(OPERATOR_FEATURE_SUFFIX)$(GDB_FEATURE_SUFFIX)
kernel_rv_final_debug_flag := $(CARGO_PROFILE_ARG) --target riscv64gc-unknown-none-elf \
                              --no-default-features \
                              --features qemu-riscv64-opensbi,dashboard-debug,$(HEAP_ALLOCATOR_FEATURE)$(EXTRA_FEATURE_SUFFIX)$(OPERATOR_FEATURE_SUFFIX)$(GDB_FEATURE_SUFFIX)

kernel_rv_build_artifact_path := ./target/riscv64gc-unknown-none-elf/$(if $(filter 1,$(GDB_BUILD)),gdb,release)

kernel_la_flag := $(CARGO_PROFILE_ARG) --target loongarch64-unknown-none \
                  --no-default-features \
                  --features qemu-loongarch64-virt,$(HEAP_ALLOCATOR_FEATURE)$(EXTRA_FEATURE_SUFFIX)$(OPERATOR_FEATURE_SUFFIX)$(GDB_FEATURE_SUFFIX)
kernel_la_pre_flag := $(kernel_la_flag)
kernel_la_final_flag := $(kernel_la_flag)

kernel_la_build_artifact_path := ./target/loongarch64-unknown-none/$(if $(filter 1,$(GDB_BUILD)),gdb,release)
GDB_PORT ?= $(PORT)
GDB_WAIT ?= $(START_PAUSED)
LA_GDB_ELF ?= ./kernel-la-pre-gdb

SELECTED_BUILD_TARGET := $(if $(filter rv-pre,$(CONFIG_KEY)),kernel-rv-pre,\
                         $(if $(filter rv-final,$(CONFIG_KEY)),kernel-rv-final,\
                         $(if $(filter la-pre,$(CONFIG_KEY)),kernel-la-pre,\
                         $(if $(filter la-final,$(CONFIG_KEY)),kernel-la-final,))))
SELECTED_CHECK_TARGET := $(if $(filter rv,$(ARCH)),rv_check,$(if $(filter la,$(ARCH)),la_check,))
SELECTED_RV_FLAG := $(if $(filter final,$(PROFILE)),$(kernel_rv_final_flag),$(kernel_rv_pre_flag))
SELECTED_LA_FLAG := $(if $(filter final,$(PROFILE)),$(kernel_la_final_flag),$(kernel_la_pre_flag))
SELECTED_KERNEL := ./kernel-$(ARCH)-$(PROFILE)$(GDB_SUFFIX)
SELECTED_RUN_SCRIPT := ./scripts/run/$(ARCH)_$(PROFILE)_run.sh
DEBUG_PROFILE := $(ARCH)-$(PROFILE)

define TRACE
	@$(call TRACE_CMD,$(1))
endef
define DEBUG
	@$(call DEBUG_CMD,$(1))
endef
define INFO
	@$(call INFO_CMD,$(1))
endef
define WARNING
	@$(call WARN_CMD,$(1))
endef
define WARN
	@$(call WARN_CMD,$(1))
endef
define ERROR
	@$(call ERROR_CMD,$(1),$(2)); exit $(2)
endef

# `*_CMD` 可在复合 Shell 语句中使用；上层宏用于普通 recipe 行。
# `subst` 兼容历史调用中多余的双引号，避免 printf 对多个参数重复应用格式串。
TRACE_CMD = printf '%b[Makefile]%b\t%b[TRACE]%b\t%s\n' "$(COLOR_ANSI_PURPLE)" "$(COLOR_ANSI_CLEAR)" "$(COLOR_ANSI_CYAN)" "$(COLOR_ANSI_CLEAR)" '$(subst ",,$(strip $(1)))'
DEBUG_CMD = printf '%b[Makefile]%b\t%b[DEBUG]%b\t%s\n' "$(COLOR_ANSI_PURPLE)" "$(COLOR_ANSI_CLEAR)" "$(COLOR_ANSI_BLUE)" "$(COLOR_ANSI_CLEAR)" '$(subst ",,$(strip $(1)))'
INFO_CMD = printf '%b[Makefile]%b\t%b[INFO]%b\t%s\n' "$(COLOR_ANSI_PURPLE)" "$(COLOR_ANSI_CLEAR)" "$(COLOR_ANSI_GREEN)" "$(COLOR_ANSI_CLEAR)" '$(subst ",,$(strip $(1)))'
WARN_CMD = printf '%b[Makefile]%b\t%b[WARN]%b\t%s\n' "$(COLOR_ANSI_PURPLE)" "$(COLOR_ANSI_CLEAR)" "$(COLOR_ANSI_YELLOW)" "$(COLOR_ANSI_CLEAR)" '$(subst ",,$(strip $(1)))' >&2
ERROR_CMD = printf '%b[Makefile]%b\t%b[ERROR]%b\t%s exit_code=%s\n' "$(COLOR_ANSI_PURPLE)" "$(COLOR_ANSI_CLEAR)" "$(COLOR_ANSI_RED)" "$(COLOR_ANSI_CLEAR)" '$(subst ",,$(strip $(1)))' '$(2)' >&2

help:
	@echo "  make stat [DIR=..]                  全部开发分支贡献度（默认整个仓库，DETAILS=1 查看明细）"
	@echo "WaterOS 统一入口（默认 ARCH=rv PROFILE=pre SMP=8 SNAPSHOT=1）"
	@echo "  make setup-rust                     安装清单中的 Rust 和两个裸机目标"
	@echo "  make setup ARCH=rv                  准备工具链和 Cargo 缓存，检查 QEMU 依赖"
	@echo "  make doctor-build ARCH=la           只检查构建与回归工具"
	@echo "  make test-host                      离线检查组件依赖、宿主测试、脚本和文档"
	@echo "  make test-qemu ARCH=rv SMP=2        内核行为回归，可设 CASE='fd ipc'"
	@echo "  make test-boot ARCH=la SMP=2        initramfs 启动回归"
	@echo "  make test ARCH=rv SMP=2             依次运行宿主、内核和启动回归"
	@echo "  make build ARCH=rv PROFILE=pre       构建内核"
	@echo "  make check ARCH=la PROFILE=final     检查内核"
	@echo "  make run ARCH=rv PROFILE=final       由用户态 /init 选择工作负载"
	@echo "  make run SDCARD=none                仅启动内存根与交互终端"
	@echo "  make boot ARCH=rv INITRD=FILE        复用已构建内核，外部 newc 覆盖内嵌归档"
	@echo "  WATEROS_INITRAMFS_RV / WATEROS_INITRAMFS_LA 指定构建时嵌入的预制 newc 文件"
	@echo "  make shell ARCH=rv PROFILE=pre       进入交互 shell"
	@echo "  make run EXTRA_FEATURES=display-demo 启动 VirtIO GPU 欢迎页"
	@echo "  make run MODE=run SCRIPT=/root/x.sh  构建 operator-run 内核并运行脚本"
	@echo "  make debug ARCH=rv PROFILE=pre       自动启动并 watch"
	@echo "  make debug-server ARCH=rv PROFILE=pre  手动挡：终端一启动 QEMU"
	@echo "  make gdb                             手动挡：终端二连接"
	@echo "  make dd_img_vf2 DEVICE=/dev/sdX     烧录 VisionFive 2 整盘镜像（先 cd user && make disk）"
	@echo "  make vf2_img_latest                  UI 有更新时自动重建 VisionFive 2 整盘镜像"
	@echo "  make dd_img_2k1000 DEVICE=/dev/sdX  烧录 Loongson 2K1000 可启动整盘镜像"
	@echo "  FILESYSTEM_IMAGES=a.ext4,b.ext4 FILESYSTEM_TYPES=83,83  为 user 整盘镜像追加文件系统分区"
	@echo "  make la2k_tftp                       构建 SATA 镜像、内核并启动 2K1000 TFTP 服务"
	@echo "  make la2k_tftp_prepare               仅准备分片镜像与 U-Boot 烧录脚本"
	@echo "  make snapshot / make watch           附加当前活动会话"
	@echo "  make doctor                          检查 GDB/QEMU/符号工具"
	@echo "  make show-config                     显示当前最终生效配置"
	@echo "  make configure                       刷新 feature 树，保留已有 config.conf"
	@echo "  make apply_features[_la]             备份并修改显式选中的默认 features"
	@echo "  make revert_features                 从 .wosbak 恢复清单，覆盖备份后的清单编辑"
	@echo "  make clean                           清理构建产物，保留配置和清单备份"
	@echo ""
	@echo "常用变量：SMP MODE SCRIPT GUEST_SHELL SNAPSHOT WRITE_DISK SDCARD INITRD"
	@echo "图形变量：EXTRA_FEATURES=gui|user-graphics GRAPHICS=1 GRAPHICS_BACKEND=auto|gtk|sdl|cocoa|none"
	@echo "镜像默认值：RV_PRE_IMAGE RV_FINAL_IMAGE LA_PRE_IMAGE LA_FINAL_IMAGE"
	@echo "Make 不维护测试目录；auto 模式由 /init 和 /etc/init.sh 选择启动流程。"

show-config:
	@echo "WaterOS 当前配置"
	@printf "  %-18s %s\n" "INITRD" "$(if $(strip $(INITRD)),$(INITRD),(内嵌))"
	@printf "  %-18s %s\n" "ARCH" "$(ARCH)"
	@printf "  %-18s %s\n" "PROFILE" "$(PROFILE)"
	@printf "  %-18s %s\n" "KERNEL" "$(SELECTED_KERNEL)"
	@printf "  %-18s %s\n" "SDCARD" "$(SDCARD)"
	@printf "  %-18s %s\n" "SMP" "$(SMP)"
	@printf "  %-18s %s\n" "MODE" "$(MODE)"
	@printf "  %-18s %s\n" "SCRIPT" "$(if $(strip $(SCRIPT)),$(SCRIPT),(空))"
	@printf "  %-18s %s\n" "GUEST_SHELL" "$(if $(strip $(GUEST_SHELL)),$(GUEST_SHELL),(自动选择))"
	@printf "  %-18s %s\n" "OPERATOR_FEATURE" "$(if $(strip $(OPERATOR_FEATURE)),$(OPERATOR_FEATURE),(用户态自动选择))"
	@printf "  %-18s %s\n" "SNAPSHOT" "$(SNAPSHOT)"
	@printf "  %-18s %s\n" "WRITE_DISK" "$(WRITE_DISK)"
	@printf "  %-18s %s\n" "PORT" "$(PORT)"
	@printf "  %-18s %s\n" "START_PAUSED" "$(START_PAUSED)"
	@printf "  %-18s %s\n" "FAULTS" "$(FAULTS)"
	@printf "  %-18s %s\n" "EXTRA_FEATURES" "$(if $(strip $(EXTRA_FEATURES)),$(EXTRA_FEATURES),(空))"
	@printf "  %-18s %s\n" "GRAPHICS" "$(GRAPHICS)"
	@printf "  %-18s %s\n" "GRAPHICS_BACKEND" "$(GRAPHICS_BACKEND)"

validate-config:
	@case "$(ARCH)" in rv|la) ;; *) $(call ERROR_CMD,无效架构 value=$(ARCH) allowed=rv$(COMMA)la,2); exit 2 ;; esac
	@case "$(PROFILE)" in pre|final) ;; *) $(call ERROR_CMD,无效镜像配置 value=$(PROFILE) allowed=pre$(COMMA)final,2); exit 2 ;; esac
	@case "$(MODE)" in auto|shell|run) ;; *) $(call ERROR_CMD,无效运行模式 value=$(MODE) allowed=auto$(COMMA)shell$(COMMA)run,2); exit 2 ;; esac
	@case "$(SMP)" in 1|2|3|4|5|6|7|8) ;; *) $(call ERROR_CMD,无效 CPU 数量 value=$(SMP) range=1..8,2); exit 2 ;; esac
	@case "$(SNAPSHOT)" in 0|1) ;; *) $(call ERROR_CMD,无效快照开关 value=$(SNAPSHOT) allowed=0$(COMMA)1,2); exit 2 ;; esac
	@case "$(WRITE_DISK)" in 0|1) ;; *) $(call ERROR_CMD,无效磁盘写入开关 value=$(WRITE_DISK) allowed=0$(COMMA)1,2); exit 2 ;; esac
	@test -n "$(SDCARD)" || { $(call ERROR_CMD,未配置根文件系统镜像 variable=SDCARD,2); exit 2; }
	@case "$(FAULTS)" in 0|1) ;; *) $(call ERROR_CMD,无效故障注入开关 value=$(FAULTS) allowed=0$(COMMA)1,2); exit 2 ;; esac
	@case "$(START_PAUSED)" in 0|1) ;; *) $(call ERROR_CMD,无效暂停启动开关 value=$(START_PAUSED) allowed=0$(COMMA)1,2); exit 2 ;; esac
	@case "$(GRAPHICS)" in 0|1) ;; *) $(call ERROR_CMD,无效图形开关 value=$(GRAPHICS) allowed=0$(COMMA)1,2); exit 2 ;; esac
	@if [[ "$(MODE)" == run ]]; then \
		test -n "$(SCRIPT)" || { $(call ERROR_CMD,运行脚本未配置 mode=run variable=SCRIPT,2); exit 2; }; \
		[[ "$(SCRIPT)" == /* ]] || { $(call ERROR_CMD,Guest 脚本必须使用绝对路径 value=$(SCRIPT),2); exit 2; }; \
	elif [[ -n "$(SCRIPT)" ]]; then \
		$(call ERROR_CMD,当前模式不接受运行脚本 mode=$(MODE) script=$(SCRIPT),2); exit 2; \
	fi
	@if [[ -n "$(GUEST_SHELL)" && "$(GUEST_SHELL)" != /* ]]; then \
		$(call ERROR_CMD,Guest Shell 必须使用绝对路径 value=$(GUEST_SHELL),2); exit 2; \
	fi
	@if ! [[ "$(PORT)" =~ ^[0-9]+$$ ]] || (( $(PORT) < 1 || $(PORT) > 65535 )); then \
		$(call ERROR_CMD,无效调试端口 value=$(PORT) range=1..65535,2); exit 2; \
	fi

build: validate-config $(SELECTED_BUILD_TARGET)

run: build
	@$(MAKE) --no-print-directory boot

boot: validate-config
	$(call INFO, "启动 $(SELECTED_KERNEL) SMP=$(SMP) snapshot=$(SNAPSHOT)")
	@WOS_KERNEL="$(SELECTED_KERNEL)" WOS_INITRD="$(INITRD)" WOS_SMP="$(SMP)" \
	 WOS_QEMU_SNAPSHOT="$(SNAPSHOT)" \
	 WOS_GRAPHICS="$(GRAPHICS)" WOS_QEMU_DISPLAY="$(GRAPHICS_BACKEND)" \
	 WOS_WRITE_DISK="$(WRITE_DISK)" WOS_SDCARD="$(SDCARD)" \
	 python3 ./scripts/run/qemu_run.py --arch "$(ARCH)" --profile "$(PROFILE)"

shell:
	@$(MAKE) --no-print-directory run ARCH="$(ARCH)" PROFILE="$(PROFILE)" SMP="$(SMP)" \
		MODE=shell SCRIPT= GUEST_SHELL="$(GUEST_SHELL)" SNAPSHOT="$(SNAPSHOT)" \
		WRITE_DISK="$(WRITE_DISK)" SDCARD="$(SDCARD)" EXTRA_FEATURES="$(EXTRA_FEATURES)"

debug: validate-config
	@WATEROS_MODE="$(MODE)" WATEROS_OPERATOR_SCRIPT="$(SCRIPT)" \
	 WATEROS_OPERATOR_SHELL="$(GUEST_SHELL)" WOS_SDCARD="$(SDCARD)" \
	 WOS_QEMU_SNAPSHOT="$(SNAPSHOT)" WOS_EXTRA_FEATURES="$(EXTRA_FEATURES)" \
	 WOS_GRAPHICS="$(GRAPHICS)" WOS_QEMU_DISPLAY="$(GRAPHICS_BACKEND)" \
	 python3 ./scripts/debug/wateros_debug.py run "$(DEBUG_PROFILE)" --smp "$(SMP)" \
		--port "$(PORT)" $(if $(filter 1,$(WRITE_DISK)),--write-disk,) \
		$(if $(filter 1,$(FAULTS)),--faults,)

debug-server: validate-config
	@WATEROS_MODE="$(MODE)" WATEROS_OPERATOR_SCRIPT="$(SCRIPT)" \
	 WATEROS_OPERATOR_SHELL="$(GUEST_SHELL)" WOS_SDCARD="$(SDCARD)" \
	 WOS_QEMU_SNAPSHOT="$(SNAPSHOT)" WOS_EXTRA_FEATURES="$(EXTRA_FEATURES)" \
	 WOS_GRAPHICS="$(GRAPHICS)" WOS_QEMU_DISPLAY="$(GRAPHICS_BACKEND)" \
	 python3 ./scripts/debug/wateros_debug.py server "$(DEBUG_PROFILE)" --smp "$(SMP)" \
		--port "$(PORT)" $(if $(filter 0,$(START_PAUSED)),--no-start-paused,) \
		$(if $(filter 1,$(WRITE_DISK)),--write-disk,) $(if $(filter 1,$(FAULTS)),--faults,)

snapshot:
	@python3 ./scripts/debug/wateros_debug.py snapshot $(if $(filter 1,$(LEAVE_STOPPED)),--leave-stopped,)

watch:
	@python3 ./scripts/debug/wateros_debug.py watch

gdb:
	@python3 ./scripts/debug/wateros_debug.py gdb

setup-rust:
	@python3 scripts/setup/environment.py --rust-only --install

setup:
	@python3 scripts/setup/environment.py --arch "$(ARCH)" --install
	@cargo fetch --locked
	@python3 scripts/testing/host_tests.py --fetch

doctor-build:
	@python3 scripts/setup/environment.py --arch "$(ARCH)"

test-host:
	@python3 -B scripts/maintenance/check_dependencies.py
	@python3 scripts/testing/host_tests.py
	@python3 -B -m unittest discover -s scripts/tests
	@python3 -B scripts/config/test_features.py
	@python3 scripts/maintenance/check_offline_docs.py --content-audit

test-qemu: doctor-build
	@python3 scripts/testing/kernel_design_smoke.py --arch "$(ARCH)" --smp "$(SMP)" $(foreach c,$(CASE),--case "$(c)")

test-boot: doctor-build
	@python3 scripts/testing/initramfs_smoke.py --arch "$(ARCH)" --smp "$(SMP)"

# 两个回归都会生成同名内核，即使启用并行 Make 也必须顺序运行。
test: test-host
	@$(MAKE) test-qemu
	@$(MAKE) test-boot

doctor:
	@python3 ./scripts/debug/wateros_debug.py doctor


version:
	$(call INFO, "当前版本信息如下：")
	@echo -e "$(COLOR_ANSI_CYAN)WaterOS\t$(COLOR_ANSI_WHITE)--version\t$(VERSION)"

stat:
	@python3 ./scripts/maintenance/stat_contribute.py "$(if $(DIR),$(DIR),..)" $(if $(filter 1,$(DETAILS)),--details,)

configure ./config.conf ./feature-tree.txt:
	@bash ./scripts/config/configure.bash

kernel:

$(kernel_rv_build_artifact_path)/wateros: $(kernel_rv_dependencies) kernel
	$(call INFO, "开始构建 riscv64 内核...")
	@$(cargo_build) $(kernel_rv_flag)
	$(call INFO,"构建成功！");

kernel-rv: kernel-rv-best

kernel-rv-best: kernel-rv-final
	@cp ./kernel-rv-final ./kernel-rv

$(kernel_la_build_artifact_path)/wateros: $(common_dependencies) kernel
	$(call INFO, "开始构建 loongarch64 内核...")
	@$(cargo_build) $(kernel_la_flag)
	$(call INFO,"构建成功！");

kernel-la: kernel-la-best

kernel-la-best: kernel-la-final
	@cp ./kernel-la-final ./kernel-la

kernel-rv-strip-image: $(kernel_rv_build_artifact_path)/wateros
	$(call INFO,"清除文件元数据...");
	@rust-objcopy --strip-all $(kernel_rv_build_artifact_path)/wateros -O binary target/riscv64gc-unknown-none-elf/release/wateros.bin
	$(call INFO, "清除完成！请见target/riscv64gc-unknown-none-elf/release/wateros.bin")

rv_elf_info: kernel-rv
	$(call INFO, "内核文件 elf 头部信息")
	@readelf -h ./kernel-rv
	$(call INFO, "内核文件 elf 段信息")
	@readelf -S ./kernel-rv
	$(call INFO, "内核文件 elf 符号表")
	@readelf -s ./kernel-rv

la_elf_info: kernel-la
	$(call INFO, "内核文件 elf 头部信息")
	@readelf -h ./kernel-la
	$(call INFO, "内核文件 elf 段信息")
	@readelf -S ./kernel-la
	$(call INFO, "内核文件 elf 符号表")
	@readelf -s ./kernel-la

kernel-rv-pre: version
	$(call INFO, "构建 riscv64 统一内核（pre 命名兼容产物）...")
	@$(cargo_build) $(kernel_rv_pre_flag)
	@cp $(kernel_rv_build_artifact_path)/wateros ./kernel-rv-pre$(GDB_SUFFIX)

kernel-rv-final: version
	$(call INFO, "构建 riscv64 统一内核（final 命名兼容产物）...")
	@$(cargo_build) $(kernel_rv_final_flag)
	@cp $(kernel_rv_build_artifact_path)/wateros ./kernel-rv-final$(GDB_SUFFIX)

kernel-rv-final-log: version
	$(call INFO, "构建带停滞诊断的 riscv64 统一内核...")
	@$(cargo_build) $(kernel_rv_final_log_flag)
	@cp $(kernel_rv_build_artifact_path)/wateros ./kernel-rv-final-log$(GDB_SUFFIX)

kernel-rv-final-debug: version
	$(call INFO, "构建带 dashboard 的 riscv64 决赛调试内核...")
	@$(cargo_build) $(kernel_rv_final_debug_flag)
	@cp $(kernel_rv_build_artifact_path)/wateros ./kernel-rv-final-debug$(GDB_SUFFIX)

rv_pre_run:
	$(call WARNING, "rv_pre_run 已弃用，请使用 make run ARCH=rv PROFILE=pre")
	@$(MAKE) --no-print-directory run ARCH=rv PROFILE=pre

rv_final_run:
	$(call WARNING, "rv_final_run 已弃用，请使用 make run ARCH=rv PROFILE=final")
	@$(MAKE) --no-print-directory run ARCH=rv PROFILE=final

rv_final_run_log:
	$(call WARNING, "rv_final_run_log 已弃用，请使用统一 run 入口")
	@$(MAKE) --no-print-directory run ARCH=rv PROFILE=final EXTRA_FEATURES=stall-debug 2>&1 | tee output.log

rv_final_debug_run:
	$(call WARNING, "rv_final_debug_run 已弃用，请使用统一 run 入口")
	@$(MAKE) --no-print-directory run ARCH=rv PROFILE=final EXTRA_FEATURES=dashboard-debug

# 兼容旧脚本调用：旧目标按初赛语义执行。
rv_qemu_run: rv_pre_run

rv_qemu_run_snapshot: kernel-rv
	$(call INFO, "开始运行 riscv64 内核 snapshot 模式，不写回 sdcard-rv.img")
	@bash ./scripts/run/rv_qemu_run_snapshot.sh
	$(call INFO, "riscv64 内核运行结束 snapshot")

.PHONY: rv_qemu_run_snapshot

kernel-la-pre: version
	$(call INFO, "构建 loongarch64 统一内核（pre 命名兼容产物）...")
	@$(cargo_build) $(kernel_la_pre_flag)
	@cp $(kernel_la_build_artifact_path)/wateros ./kernel-la-pre$(GDB_SUFFIX)

kernel-la-final: version
	$(call INFO, "构建 loongarch64 统一内核（final 命名兼容产物）...")
	@$(cargo_build) $(kernel_la_final_flag)
	@cp $(kernel_la_build_artifact_path)/wateros ./kernel-la-final$(GDB_SUFFIX)

la_pre_run:
	$(call WARNING, "la_pre_run 已弃用，请使用 make run ARCH=la PROFILE=pre")
	@$(MAKE) --no-print-directory run ARCH=la PROFILE=pre

la_final_run:
	$(call WARNING, "la_final_run 已弃用，请使用 make run ARCH=la PROFILE=final")
	@$(MAKE) --no-print-directory run ARCH=la PROFILE=final

la_final_run_log:
	$(call WARNING, "la_final_run_log 已弃用，请使用统一 run 入口")
	@$(MAKE) --no-print-directory run ARCH=la PROFILE=final EXTRA_FEATURES=stall-debug 2>&1 | tee output.log

# 旧 -gdb 目标保留两终端语义：终端一启动 server，终端二 make gdb。
rv_pre_run-gdb:
	$(call WARNING, "rv_pre_run-gdb 已弃用，请使用 make debug-server ARCH=rv PROFILE=pre")
	@$(MAKE) --no-print-directory debug-server ARCH=rv PROFILE=pre START_PAUSED="$(GDB_WAIT)" PORT="$(GDB_PORT)" FAULTS="$(GDB_FAULTS)"

rv_final_run-gdb rv_final_run_log-gdb rv_final_debug_run-gdb:
	$(call WARNING, "$@ 已弃用，请使用 make debug-server ARCH=rv PROFILE=final")
	@$(MAKE) --no-print-directory debug-server ARCH=rv PROFILE=final \
		START_PAUSED="$(GDB_WAIT)" PORT="$(GDB_PORT)" FAULTS="$(GDB_FAULTS)" \
		EXTRA_FEATURES="$(if $(findstring run_log,$@),stall-debug,$(if $(findstring debug_run,$@),dashboard-debug,))"

la_pre_run-gdb:
	$(call WARNING, "la_pre_run-gdb 已弃用，请使用 make debug-server ARCH=la PROFILE=pre")
	@$(MAKE) --no-print-directory debug-server ARCH=la PROFILE=pre START_PAUSED="$(GDB_WAIT)" PORT="$(GDB_PORT)" FAULTS="$(GDB_FAULTS)"

la_final_run-gdb la_final_run_log-gdb:
	$(call WARNING, "$@ 已弃用，请使用 make debug-server ARCH=la PROFILE=final")
	@$(MAKE) --no-print-directory debug-server ARCH=la PROFILE=final \
		START_PAUSED="$(GDB_WAIT)" PORT="$(GDB_PORT)" FAULTS="$(GDB_FAULTS)" \
		EXTRA_FEATURES="$(if $(findstring run_log,$@),stall-debug,)"

la_gdb_snapshot:
	@test -f "$(LA_GDB_ELF)" || \
		(echo "找不到 ELF: $(LA_GDB_ELF)；请先构建对应 LA 内核" && exit 1)
	@python3 ./scripts/debug/wateros_debug.py snapshot --arch la \
		--elf "$(LA_GDB_ELF)" --port "$(GDB_PORT)"

# 兼容旧脚本调用：旧目标按初赛语义执行。
la_qemu_run: la_pre_run

la_qemu_run_snapshot: kernel-la
	$(call INFO, "开始运行 loongarch64 内核 snapshot 模式，不写回 sdcard-la.img")
	@bash ./scripts/run/la_qemu_run_snapshot.sh
	$(call INFO, "loongarch64 内核运行结束 snapshot")

rv_qemu_run_with_log: kernel-rv
	$(call INFO, "开始运行 riscv64 内核...")
	@bash ./scripts/run/rv_qemu_run_with_log.sh
	$(call INFO, "riscv64 内核运行结束, 调试信息请见qemu.log")

rv_pc_watch: kernel-rv
	$(call INFO, "riscv64 PC 变动监视（仅 PC 变化时打印）...")
	@python3 ./scripts/debug/pc_trace_watch.py --arch rv --elf ./kernel-rv
	$(call INFO, "PC 监视已结束")

rv_symbol_at: kernel-rv
	@test -n "$(ADDR)" || (echo "用法: make rv_symbol_at ADDR=0x80201234" && exit 1)
	@python3 ./scripts/debug/resolve_pc_symbol.py --arch rv --elf ./kernel-rv $(ADDR)

la_pc_watch: kernel-la
	$(call INFO, "loongarch64 PC 变动监视（仅 PC 变化时打印）...")
	@python3 ./scripts/debug/pc_trace_watch.py --arch la --elf ./kernel-la
	$(call INFO, "PC 监视已结束")

la_symbol_at: kernel-la
	@test -n "$(ADDR)" || (echo "用法: make la_symbol_at ADDR=0x90001234" && exit 1)
	@python3 ./scripts/debug/resolve_pc_symbol.py --arch la --elf ./kernel-la $(ADDR)


rv_check:
	$(call INFO, "开始对 riscv 平台进行 cargo check ...")
	@$(operator_env) $(cargo_env) cargo check $(SELECTED_RV_FLAG)
	$(call INFO, "对 riscv 平台的 cargo check 完成！")

la_check:
	$(call INFO, "开始对 loongarch64 平台进行 cargo check ...")
	@$(operator_env) $(cargo_env) cargo check $(SELECTED_LA_FLAG)
	$(call INFO, "对 loongarch64 平台的 cargo check 完成！")

jh7110_check:
	$(call INFO, "开始对 jh7110-visionfive2 平台进行 cargo check ...")
	@$(operator_env) $(cargo_env) cargo check --no-default-features \
		--features jh7110-visionfive2 --target riscv64gc-unknown-none-elf
	$(call INFO, "对 jh7110-visionfive2 平台的 cargo check 完成！")

la2k_check:
	$(call INFO, "开始对 loongson2k1000la 平台进行 cargo check ...")
	@$(operator_env) RUSTFLAGS="$(la2k_rustflags)" cargo check $(la2k_build_std_flags) --no-default-features \
		--features loongson2k1000la --target loongarch64-unknown-none
	$(call INFO, "对 loongson2k1000la 平台的 cargo check 完成！")

# Loongson 2K1000LA 内核构建。QEMU/调试仍保留 ELF 与 uImage，真机启动
# 使用同一 payload 的裸二进制，通过 U-Boot `go` 绕过 legacy bootm handoff。
kernel-la2k:
	$(call INFO, "开始构建 loongson2k1000la 内核...")
	@$(operator_env) RUSTFLAGS="$(la2k_rustflags)" cargo build $(la2k_build_std_flags) $(CARGO_PROFILE_ARG) --no-default-features \
		--features loongson2k1000la --target loongarch64-unknown-none
	@cp ./target/loongarch64-unknown-none/release/wateros ./kernel-la2k
	$(call INFO, "loongson2k1000la 内核构建完成！")

la2k_raw: kernel-la2k
	@loongarch64-linux-gnu-objcopy -O binary --strip-all --remove-section=.kernel.heap \
		./kernel-la2k ./kernel-la2k.bin
	$(call INFO, "loongson2k1000la 裸内核生成完成：kernel-la2k.bin")

la2k_uimage: la2k_raw
	@if mkimage -A loongarch -O linux -T kernel -C none \
		-a 0x98000000 -e 0x98000000 \
		-n "WaterOS 2K1000LA" -d ./kernel-la2k.bin ./kernel-la2k.ui 2>/dev/null; then \
		echo "[Makefile] [INFO] uImage（mkimage）生成完成：kernel-la2k.ui"; \
	else \
		python3 ./scripts/root_image/mk_uimage.py \
			--input ./kernel-la2k.bin --output ./kernel-la2k.ui \
			--load 0x98000000 --entry 0x98000000 \
			--name "WaterOS 2K1000LA"; \
	fi

LA2K_BOOT_DIR ?= ./build/la2k-boot
LA2K_BOOT_SIZE_MB ?= 16
LA2K_DTB_SOURCE ?= ./scripts/root_image/loongson2k1000.dts
LA2K_DTB_FILE ?= ./build/loongson2k1000.dtb

la2k_dtb:
	@mkdir -p "$(dir $(LA2K_DTB_FILE))"
	@dtc -q -I dts -O dtb -o "$(LA2K_DTB_FILE)" "$(LA2K_DTB_SOURCE)"
	$(call INFO, "Loongson 2K1000 DTB 生成完成：$(LA2K_DTB_FILE)")

la2k_bootdir: la2k_raw la2k_dtb
	@mkdir -p "$(LA2K_BOOT_DIR)"
	@cp ./kernel-la2k.bin "$(LA2K_BOOT_DIR)/kernel-la2k.bin"
	@cp "$(LA2K_DTB_FILE)" "$(LA2K_BOOT_DIR)/loongson2k1000.dtb"
	@if mkimage -A loongarch -T script -C none -n "WaterOS 2K1000 boot" \
		-d ./scripts/root_image/boot-loongson2k1000.cmd "$(LA2K_BOOT_DIR)/boot.scr" 2>/dev/null; then \
		:; \
	else \
		mkimage -T script -C none -n "WaterOS 2K1000 boot" \
			-d ./scripts/root_image/boot-loongson2k1000.cmd "$(LA2K_BOOT_DIR)/boot.scr"; \
	fi
	@cp ./scripts/root_image/loongson2k1000-uEnv.txt "$(LA2K_BOOT_DIR)/uEnv.txt"
	$(call INFO, "Loongson 2K1000 启动素材目录：$(LA2K_BOOT_DIR)")

la2k_bootscr: la2k_bootdir
	@cp "$(LA2K_BOOT_DIR)/boot.scr" ./build/wateros-2k1000.scr
	$(call INFO, "Loongson 2K1000 SATA 启动脚本生成完成：./build/wateros-2k1000.scr")

# 2K1000 SATA GPT 整盘布局：P1 FAT 启动分区（raw/DTB/boot.scr），P2 EXT4 rootfs。
LA2K_PACKAGE ?= minimal
LA2K_PARTITION_TABLE ?= gpt
LA2K_IMAGE ?= ../user/build/images/wateros-la.img

la2k_image: la2k_bootscr
	@WATEROS_USER_CFLAGS="-mstrict-align" $(MAKE) -C ../user disk ARCH=la PACKAGE="$(LA2K_PACKAGE)" \
		PARTITION_TABLE="$(LA2K_PARTITION_TABLE)" OUTPUT="$(LA2K_IMAGE:.img=.ext4)" \
		BOOT_DIR="$(abspath $(LA2K_BOOT_DIR))" BOOT_LAYOUT=boot-root \
		BOOT_SIZE_MB="$(LA2K_BOOT_SIZE_MB)" \
		FILESYSTEM_IMAGES="$(FILESYSTEM_IMAGES_ABS)" FILESYSTEM_TYPES="$(FILESYSTEM_TYPES)"

LA2K_TFTP_SERVER_IP ?= 192.168.1.2
LA2K_TFTP_ROOT ?= ./build/la2k-tftp
LA2K_TFTP_BOARD_IP ?= 192.168.1.20
LA2K_TFTP_CHUNK_MB ?= 32
LA2K_TFTP_ARGS = --image "$(LA2K_IMAGE)" --boot-dir "$(LA2K_BOOT_DIR)" \
	--tftp-root "$(LA2K_TFTP_ROOT)" --server-ip "$(LA2K_TFTP_SERVER_IP)" \
	--board-ip "$(LA2K_TFTP_BOARD_IP)" --chunk-mb "$(LA2K_TFTP_CHUNK_MB)"

la2k_tftp_prepare: la2k_image
	@bash ./scripts/la2k/prepare_tftp.sh $(LA2K_TFTP_ARGS) --prepare-only

la2k_tftp: la2k_image
	@bash ./scripts/la2k/prepare_tftp.sh $(LA2K_TFTP_ARGS)

# VisionFive 2 / JH7110（U-Boot/uImage）构建与打包
kernel-jh7110:
	$(call INFO, "开始构建 jh7110-visionfive2 内核...")
	@$(operator_env) $(cargo_env) cargo build $(CARGO_PROFILE_ARG) --no-default-features \
		--features jh7110-visionfive2 --target riscv64gc-unknown-none-elf
	@cp ./target/riscv64gc-unknown-none-elf/release/wateros ./kernel-jh7110
	$(call INFO, "jh7110-visionfive2 内核构建完成！")

jh7110_uimage: kernel-jh7110
	@riscv64-linux-gnu-objcopy -O binary --strip-all --remove-section=.kernel.heap \
		./kernel-jh7110 ./kernel-jh7110.bin
	@if mkimage -A riscv -O linux -T kernel -C none \
		-a 0x40200000 -e 0x40200000 \
		-n "WaterOS VisionFive 2" -d ./kernel-jh7110.bin ./kernel-jh7110.ui 2>/dev/null; then \
		echo "[Makefile] [INFO] uImage（mkimage）生成完成：kernel-jh7110.ui"; \
	else \
		python3 ./scripts/root_image/mk_uimage.py \
			--input ./kernel-jh7110.bin --output ./kernel-jh7110.ui \
			--load 0x40200000 --entry 0x40200000 --arch riscv \
			--name "WaterOS VisionFive 2"; \
	fi

jh7110_bootdir: jh7110_uimage
	@mkdir -p ./build/jh7110-boot/extlinux
	@if cmp -s ./kernel-jh7110.ui ./build/jh7110-boot/wateros-jh7110.ui 2>/dev/null; then \
		echo "[Makefile] [INFO] jh7110 UI 未变化，保留现有启动文件"; \
	else \
		cp ./kernel-jh7110.ui ./build/jh7110-boot/wateros-jh7110.ui; \
		echo "[Makefile] [INFO] jh7110 UI 已更新"; \
	fi
	@cp ./scripts/root_image/jh7110-extlinux.conf ./build/jh7110-boot/extlinux/extlinux.conf
	@cp ./scripts/root_image/jh7110-uEnv.txt ./build/jh7110-boot/uEnv.txt
	@cp ./scripts/root_image/jh7110-vf2-uEnv.txt ./build/jh7110-boot/vf2_uEnv.txt
	@if mkimage -A riscv -T script -C none -n "WaterOS VisionFive 2 boot" \
		-d ./scripts/root_image/boot-visionfive2.cmd ./build/jh7110-boot/boot.scr 2>/dev/null; then \
		echo "[Makefile] [INFO] boot.scr 生成完成"; \
	else \
		echo "[Makefile] [WARN] mkimage 不可用，boot.scr 未生成（可手动 bootm）"; \
	fi
	$(call INFO, "启动素材目录：./build/jh7110-boot/（如需板级 DTB，放入 jh7110-starfive-visionfive-2-v1.3b.dtb）")

# 整盘镜像烧录（先由 user/ 的 make disk 生成镜像，再执行本目标）。
VF2_DD_IMAGE ?= ../user/build/images/wateros-rv.img
LA2K_DD_IMAGE ?= ../user/build/images/wateros-la.img
VF2_BOOT_UI ?= ./build/jh7110-boot/wateros-jh7110.ui

# 真实文件目标：只有启动 UI 比整盘镜像更新，或镜像尚不存在时，才重新
# 调用 user/ 的 disk 构建。这样可以避免“UI 已经换了但镜像仍是旧的”这类
# 依赖断裂，也避免每次调用便无条件重建整盘镜像。
$(VF2_BOOT_UI): jh7110_bootdir

$(VF2_DD_IMAGE): $(VF2_BOOT_UI)
	@mkdir -p "$(dir $@)"
	@$(MAKE) -C ../user vf2_disk_latest ARCH=rv \
		VF2_BOOT_DIR="$(abspath $(dir $(VF2_BOOT_UI)))" \
		VF2_BOOT_UI="$(abspath $(VF2_BOOT_UI))" \
		VF2_DISK_IMAGE="$(abspath $@)" \
		FILESYSTEM_IMAGES="$(FILESYSTEM_IMAGES_ABS)" \
		FILESYSTEM_TYPES="$(FILESYSTEM_TYPES)"

vf2_img_latest: $(VF2_DD_IMAGE)
	@echo "[Makefile] [INFO] VisionFive 2 镜像已是最新：$(VF2_DD_IMAGE)"

dd_img_vf2:
	@test -n "$(DEVICE)" || { $(call ERROR_CMD,请先指定目标块设备 variable=DEVICE example=/dev/sdX image=$(VF2_DD_IMAGE),2); exit 2; }
	@bash ./scripts/real-hardware/dd_image.sh "$(VF2_DD_IMAGE)" "$(DEVICE)"

dd_img_2k1000:
	@test -n "$(DEVICE)" || { $(call ERROR_CMD,请先指定目标块设备 variable=DEVICE example=/dev/sdX image=$(LA2K_DD_IMAGE),2); exit 2; }
	@bash ./scripts/real-hardware/dd_image.sh "$(LA2K_DD_IMAGE)" "$(DEVICE)"

# rv_link_app_asm:
# 	$(call INFO, "开始生成批处理系统的 asm 文件...")
# 	@bash ./scripts/maintenance/rv_link_app_gen.bash
# 	$(call INFO, "批处理系统的 asm 文件生成完成！详见./src/riscv/assembly_code/linke_app.asm")

check: validate-config $(SELECTED_CHECK_TARGET)
	$(call INFO, "ARCH=$(ARCH) PROFILE=$(PROFILE) check 完成！")

rv_user_mode_program:
	$(call INFO, "开始为 riscv 平台生成用户态测试用程序...")
	@$(MAKE) -C $(user_mode_program_root_dir) all
	$(call INFO, "riscv 平台用户态测试用程序生成完成！")


clean:
	$(call INFO, "开始清理构建产物...")
	@cargo clean
	@bash ./scripts/maintenance/cargo_clean_all.sh ./components/
	@rm -f ./kernel-rv >/dev/null 2>/dev/null
	@rm -f ./kernel-la >/dev/null 2>/dev/null
	$(call INFO, "构建产物清理完成，配置文件与清单备份已保留。")

all_start_info:
	$(call INFO, "开始构建完整项目...")

# `make all` 是比赛交付入口。它刻意不依赖 kernel-*-final 目标，因为那些目标会在
# os/ 顶层留下中间 ELF；交付目录中只允许出现下面两个固定文件名。这里也不接受
# MODE/EXTRA_FEATURES/GDB_BUILD/HEAP_ALLOCATOR_FEATURE 覆盖，确保每次都是已知 final
# 配置，而不是被调用者环境静默污染的实验内核。
all: all_start_info
	@find . -maxdepth 1 \( -type f -o -type l \) -name 'kernel-*' -delete
	$(call INFO, "构建 riscv64 决赛交付内核 kernel-rv...")
	@cargo build --release --target riscv64gc-unknown-none-elf \
		--no-default-features \
		--features qemu-riscv64-opensbi,heap-tlsf
	@cp ./target/riscv64gc-unknown-none-elf/release/wateros ./kernel-rv
	$(call INFO, "构建 loongarch64 决赛交付内核 kernel-la...")
	@cargo build --release --target loongarch64-unknown-none \
		--no-default-features \
		--features qemu-loongarch64-virt,heap-tlsf
	@cp ./target/loongarch64-unknown-none/release/wateros ./kernel-la
	@cmp -s ./target/riscv64gc-unknown-none-elf/release/wateros ./kernel-rv
	@cmp -s ./target/loongarch64-unknown-none/release/wateros ./kernel-la
	@readelf -h ./kernel-rv | grep -q 'Machine:.*RISC-V'
	@readelf -h ./kernel-la | grep -q 'Machine:.*LoongArch'
	@actual="$$(find . -maxdepth 1 \( -type f -o -type l \) -name 'kernel-*' \
		-printf '%f\n' | LC_ALL=C sort)"; \
	 expected="$$(printf '%s\n' kernel-la kernel-rv)"; \
	 test "$$actual" = "$$expected" || { \
		echo "错误: make all 交付物必须且只能是 kernel-la 与 kernel-rv" >&2; \
		printf '实际交付物:\n%s\n' "$$actual" >&2; \
		exit 1; \
	 }
	$(call INFO, "交付完成：仅生成 kernel-rv 与 kernel-la")

fmt:
	$(call INFO, "开始格式化项目文件...")
	@taplo fmt **/Cargo.toml
	@rustfmt **/*.rs
	$(call INFO, "项目文件格式化完成！")

apply_features: ./config.conf
	$(call INFO, "开始写入 features riscv64 ...")
	@bash ./scripts/config/apply-config-as-default-features.bash
	$(call INFO, "riscv64 features 写入完成！")

apply_features_la: ./config-loongarch64.conf
	$(call INFO, "开始写入 features loongarch64 ...")
	@bash ./scripts/config/apply-config-as-default-features.bash ./ apply config-loongarch64.conf
	$(call INFO, "loongarch64 features 写入完成！")

revert_features:
	$(call INFO, "开始回滚 features...")
	@bash ./scripts/config/apply-config-as-default-features.bash ./ revert
	$(call INFO, "features 回滚完成！")
export:
	$(call INFO, "开始导出 git 追踪文件到 GitLab 仓库...")
	@bash ./scripts/maintenance/export-to-gitlab.bash
	$(call INFO, "导出完成！")

flush_img:
	$(call INFO, "开始删除旧磁盘镜像...")
	@rm -f ./sdcard-la.img
	@rm -f ./sdcard-rv.img
	$(call INFO, "旧磁盘镜像已删除！")
	$(call INFO, "开始拷贝新磁盘镜像...")
	@cp ../test_case/sdcard-rv.img ./
	@cp ../test_case/sdcard-la.img ./
	$(call INFO, "新磁盘镜像已拷贝完成！")
	
