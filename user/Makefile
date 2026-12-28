ARCH ?= rv
# Package 组合。all 选择当前架构支持且默认启用的 package。
# 预设只负责展开为实际列表；也可以直接传逗号分隔的自定义列表。
PACKAGE ?= all
# 从 PACKAGE 展开的组合中排除 package；依赖被排除 package 的上层 package 也会跳过。
SKIP_PACKAGE ?=
# 默认按最终 staging 中所选 package 的内容自动计算；传 IMAGE_SIZE_MB=N 可固定容量。
IMAGE_SIZE_MB ?= auto
BLOCK_SIZE ?= 4096
INODE_SIZE ?= 256
BASE_IMAGE ?=
OUTPUT ?=
JOBS ?=
TOOLCHAIN_ARCHIVE ?=
FORCE ?=0
BOOT_DIR ?=
BOOT_SIZE_MB ?= 64
BOOT_LAYOUT ?= vf2
# 整盘镜像（带 GPT/MBR 分区表）开关与参数。
DISK ?= 0
PARTITION_TABLE ?= gpt
DISK_SIZE_MB ?=
FILESYSTEM_IMAGES ?=
FILESYSTEM_TYPES ?=

comma := ,
FILESYSTEM_IMAGE_ARGS := $(foreach image,$(subst $(comma), ,$(FILESYSTEM_IMAGES)),--filesystem-image $(image))
FILESYSTEM_TYPE_ARGS := $(foreach type,$(subst $(comma), ,$(FILESYSTEM_TYPES)),--filesystem-type $(type))
PYTHON ?= python3
TOOL := $(PYTHON) -B ./tools/userland.py

# 与 wos 共用 configs/presets 中的包列表，实际包名与 all 仍由 userland 解析。
COMMON := --arch $(ARCH) --packages "$(PACKAGE)"
ifneq ($(strip $(SKIP_PACKAGE)),)
COMMON += --exclude-packages "$(SKIP_PACKAGE)"
endif
ifneq ($(strip $(JOBS)),)
COMMON += --jobs $(JOBS)
endif

.PHONY: help setup doctor build initramfs image disk vf2_disk_latest overlay inspect test clean distclean

help:
	@echo "WaterOS userland / EXT4 image builder"
	@echo
	@echo "  make setup   ARCH=rv              # install the pinned RISC-V musl toolchain"
	@echo "  make setup   ARCH=la              # install the local LoongArch glibc toolchain"
	@echo "  make doctor ARCH=rv"
	@echo "  make initramfs ARCH=rv            # static BusyBox + initramfs/ -> build/images/initramfs-rv.cpio (rv/la)"
	@echo "  make image  ARCH=rv               # all supported packages (default)"
	@echo "  make image  ARCH=rv PACKAGE=minimal"
	@echo "  make image  ARCH=rv PACKAGE=operator"
	@echo "  make image  ARCH=rv PACKAGE=graphics  # Nano-X + Doom"
	@echo "  make image  ARCH=rv SKIP_PACKAGE=mgba # all，但跳过 mGBA 及其依赖者"
	@echo "  make image  ARCH=rv PACKAGE=jvm IMAGE_SIZE_MB=512  # OpenJDK 21 (RV/LA)"
	@echo "  make image  ARCH=rv PACKAGE=minecraft IMAGE_SIZE_MB=1024 # Minecraft + JDK"
	@echo "  make image  ARCH=rv PACKAGE=pacman IMAGE_SIZE_MB=512  # pacman local package install (RV)"
	@echo "  make image  ARCH=rv PACKAGE=developer             # bash + vim + git (HTTPS clone)"
	@echo "  make image  ARCH=rv PACKAGE=base-layout,busybox,operator-tools"
	@echo "  make overlay ARCH=rv PACKAGE=operator BASE_IMAGE=../os/sdcard-rv.img"
	@echo "  make disk   ARCH=rv PACKAGE=minimal BOOT_DIR=../os/build/jh7110-boot  # VF2 整盘（P3 FAT boot + P4 rootfs）"
	@echo "  make vf2_disk_latest                         复用包缓存，按当前启动素材重组默认 rv.img"
	@echo "  make disk   ARCH=la PACKAGE=minimal PARTITION_TABLE=mbr FILESYSTEM_IMAGES=a.ext4,b.ext4 FILESYSTEM_TYPES=83,83"
	@echo "  make inspect ARCH=rv"
	@echo "  make test"
	@echo
	@echo "Defaults:"
	@echo "  ARCH=rv"
	@echo "  PACKAGE=all"
	@echo "  SKIP_PACKAGE=<empty>"
	@echo "  IMAGE_SIZE_MB=auto BLOCK_SIZE=4096 INODE_SIZE=256"
	@echo "  JOBS=<host CPU count> OUTPUT=build/images/wateros-<arch>.ext4"
	@echo "  FILESYSTEM_IMAGES=<empty> FILESYSTEM_TYPES=<empty>"
	@echo "Package presets:"
	@echo "  all       = default packages supported by ARCH"
	@$(TOOL) presets
	@echo "  other     = a comma-separated custom package list"
	@echo "  SKIP_PACKAGE = comma-separated exclusions; dependent packages are skipped too"
	@echo "Toolchain overrides: RV_CROSS_COMPILE=... LA_CROSS_COMPILE=..."
	@echo "Offline setup (RV only): TOOLCHAIN_ARCHIVE=/path/to/pinned-toolchain.tar.xz"

setup:
	$(PYTHON) ./tools/setup.py --arch $(ARCH) \
		$(if $(strip $(TOOLCHAIN_ARCHIVE)),--archive $(TOOLCHAIN_ARCHIVE),) \
		$(if $(filter 1,$(FORCE)),--force,)
	$(TOOL) doctor --arch $(ARCH)

doctor:
	$(TOOL) doctor --arch $(ARCH)

build:
	$(TOOL) build $(COMMON)

initramfs:
	$(PYTHON) ./tools/initramfs.py --arch $(ARCH) \
		--output "$(if $(strip $(OUTPUT)),$(OUTPUT),build/images/initramfs-$(ARCH).cpio)" \
		$(if $(strip $(JOBS)),--jobs $(JOBS),)

image:
	$(TOOL) image $(COMMON) --image-size-mb $(IMAGE_SIZE_MB) \
		--block-size $(BLOCK_SIZE) --inode-size $(INODE_SIZE) \
		$(if $(strip $(OUTPUT)),--output "$(OUTPUT)",) \
		$(if $(filter 1,$(DISK)),--disk --partition-table $(PARTITION_TABLE) \
			$(if $(strip $(DISK_SIZE_MB)),--disk-size-mb $(DISK_SIZE_MB),) \
		$(if $(strip $(BOOT_DIR)),--boot-dir "$(BOOT_DIR)" \
				--boot-size-mb $(BOOT_SIZE_MB) --boot-layout $(BOOT_LAYOUT),) \
			$(FILESYSTEM_IMAGE_ARGS) $(FILESYSTEM_TYPE_ARGS),)

disk:
	$(MAKE) image DISK=1

# VisionFive 2 整盘镜像包含完整的启动目录。
# `disk` 保持兼容旧用法；此目标从最新的启动素材重新组盘。
VF2_BOOT_DIR ?= ../os/build/jh7110-boot
VF2_BOOT_UI ?= $(VF2_BOOT_DIR)/wateros-jh7110.ui
VF2_DISK_IMAGE ?= build/images/wateros-rv.img
# 组盘必须反映包选择、启动目录和附加镜像的变化。包级缓存独立复用。
vf2_disk_latest: $(VF2_BOOT_UI)
	@$(MAKE) image DISK=1 ARCH=rv BOOT_LAYOUT=vf2 BOOT_DIR="$(VF2_BOOT_DIR)" OUTPUT="$(basename $(VF2_DISK_IMAGE)).ext4"

overlay:
	@test -n "$(BASE_IMAGE)" || { echo "BASE_IMAGE is required" >&2; exit 2; }
	$(TOOL) overlay $(COMMON) --base-image $(BASE_IMAGE) \
		$(if $(strip $(OUTPUT)),--output "$(OUTPUT)",)

inspect:
	$(TOOL) inspect $(COMMON) $(if $(strip $(OUTPUT)),--image $(OUTPUT),)

test:
	$(PYTHON) -m unittest discover -s tests -v

clean:
	$(PYTHON) -c 'import pathlib, shutil; root=pathlib.Path("build"); [shutil.rmtree(root/name, ignore_errors=True) for name in ("images", "manifests", "packages", "staging", "work")]'

distclean:
	$(PYTHON) -c 'import shutil; shutil.rmtree("build", ignore_errors=True)'
