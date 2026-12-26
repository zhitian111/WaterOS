.DEFAULT_GOAL := help
DEVELOPMENT_TARGETS := help setup-rust setup doctor-build test-host test-qemu test-boot test
.PHONY: $(DEVELOPMENT_TARGETS)
$(DEVELOPMENT_TARGETS):
	$(MAKE) -C $(OS_DIR) $@

.PHONY: all clean la2k_check la2k_image la2k_uimage la2k_bootdir la2k_bootscr la2k_tftp_prepare la2k_tftp

OS_DIR := os
KERNEL_RV := kernel-rv
KERNEL_LA := kernel-la
CARGO_CONFIG := $(OS_DIR)/.cargo/config.toml
CARGO_CONFIG_TEMPLATE := $(OS_DIR)/cargo-vendor-config.toml

# 仅离线发布包提供 cargo-vendor。普通检出使用 Cargo 的默认源，保留本地配置。
ifneq ($(wildcard $(OS_DIR)/cargo-vendor/*/.cargo-checksum.json),)
$(CARGO_CONFIG):
	@mkdir -p $(dir $@)
	@cp -n $(CARGO_CONFIG_TEMPLATE) $@
all: $(CARGO_CONFIG)
endif

all:
	$(MAKE) -C $(OS_DIR) all
	cp $(OS_DIR)/$(KERNEL_RV) ./
	cp $(OS_DIR)/$(KERNEL_LA) ./

clean:
	$(MAKE) -C $(OS_DIR) clean
	rm -f $(KERNEL_RV) $(KERNEL_LA)

# Board-facing targets are forwarded so the repository root can be used as the
# single entry point; command-line variables are propagated by recursive make.
la2k_check la2k_image la2k_uimage la2k_bootdir la2k_bootscr la2k_tftp_prepare la2k_tftp:
	$(MAKE) -C $(OS_DIR) $@
