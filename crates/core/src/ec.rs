//! GPD EC 访问协议。
//!
//! 与 Linux `drivers/hwmon/gpd-fan.c` 完全一致的 I/O 端口序列：
//! ```text
//! 读 ECRAM[offset]:
//!   outb(0x2E, addr_port); outb(0x11, data_port);   // 选择高字节索引
//!   outb(0x2F, addr_port); outb(offset >> 8, data_port);
//!   outb(0x2E, addr_port); outb(0x10, data_port);   // 选择低字节索引
//!   outb(0x2F, addr_port); outb(offset & 0xFF, data_port);
//!   outb(0x2E, addr_port); outb(0x12, data_port);   // 选择数据寄存器
//!   outb(0x2F, addr_port); val = inb(data_port);
//! 写 ECRAM[offset] = value: 同上，最后 outb(value, data_port)
//! ```
//!
//! 关键安全约束：EC 读写必须全局串行化，并发访问会导致 EC 跑飞甚至系统宕机。

use crate::hardware::EcPorts;
use anyhow::{bail, Context, Result};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;

static EC_LOCK: Mutex<()> = Mutex::new(());

pub trait EcAccess: Send + Sync {
    fn read_ram(&self, ports: &EcPorts, offset: u16) -> Result<u8>;
    fn write_ram(&self, ports: &EcPorts, offset: u16, value: u8) -> Result<()>;

    /// 读取 16 位大端 RPM
    fn read_rpm(&self, ports: &EcPorts, offset: u16) -> Result<u16> {
        let hi = self.read_ram(ports, offset)?;
        let lo = self.read_ram(ports, offset.wrapping_add(1))?;
        Ok(((hi as u16) << 8) | lo as u16)
    }

    /// 将 0..=255 的占空比映射到 EC 的 1..=pwm_max
    fn write_pwm(&self, ports: &EcPorts, offset: u16, pwm_max: u16, duty: u8) -> Result<()> {
        let scaled = ((duty as u32 * (pwm_max as u32 - 1) + 127) / 255) as u8 + 1;
        self.write_ram(ports, offset, scaled.min(pwm_max as u8))
    }

    /// 读取当前 PWM 并反算回 0..=255
    fn read_pwm(&self, ports: &EcPorts, offset: u16, pwm_max: u16) -> Result<u8> {
        let v = self.read_ram(ports, offset)?;
        if v == 0 {
            bail!("EC PWM 寄存器为 0（自动模式或无效状态）");
        }
        Ok((((v as u32 - 1) * 255 + (pwm_max as u32 - 1) / 2) / (pwm_max as u32 - 1)) as u8)
    }
}

/// 通过 `/dev/port` 进行 x86 I/O 端口读写（需要 root/CAP_SYS_RAWIO）。
/// 使用 pread/pwrite 按端口地址偏移访问，无需 iopl。
pub struct DevPortEc {
    file: Mutex<std::fs::File>,
}

impl DevPortEc {
    pub fn open() -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open("/dev/port")
            .context("无法打开 /dev/port（需要 root 且内核需启用 CONFIG_DEVPORT）")?;
        Ok(Self { file: Mutex::new(file) })
    }

    fn outb(&self, port: u16, val: u8) -> Result<()> {
        let mut f = self.file.lock().unwrap();
        f.seek(SeekFrom::Start(port as u64))?;
        f.write_all(&[val])?;
        Ok(())
    }

    fn inb(&self, port: u16) -> Result<u8> {
        let mut f = self.file.lock().unwrap();
        f.seek(SeekFrom::Start(port as u64))?;
        let mut buf = [0u8; 1];
        f.read_exact(&mut buf)?;
        Ok(buf[0])
    }

    fn select_index(&self, ports: &EcPorts, idx: u8) -> Result<()> {
        self.outb(ports.addr_port, 0x2E)?;
        self.outb(ports.data_port, idx)?;
        Ok(())
    }

    fn set_offset(&self, ports: &EcPorts, offset: u16) -> Result<()> {
        self.select_index(ports, 0x11)?;
        self.outb(ports.addr_port, 0x2F)?;
        self.outb(ports.data_port, (offset >> 8) as u8)?;
        self.select_index(ports, 0x10)?;
        self.outb(ports.addr_port, 0x2F)?;
        self.outb(ports.data_port, (offset & 0xFF) as u8)?;
        Ok(())
    }
}

impl EcAccess for DevPortEc {
    fn read_ram(&self, ports: &EcPorts, offset: u16) -> Result<u8> {
        let _guard = EC_LOCK.lock().unwrap();
        self.set_offset(ports, offset)?;
        self.select_index(ports, 0x12)?;
        self.outb(ports.addr_port, 0x2F)?;
        self.inb(ports.data_port)
    }

    fn write_ram(&self, ports: &EcPorts, offset: u16, value: u8) -> Result<()> {
        let _guard = EC_LOCK.lock().unwrap();
        self.set_offset(ports, offset)?;
        self.select_index(ports, 0x12)?;
        self.outb(ports.addr_port, 0x2F)?;
        self.outb(ports.data_port, value)
    }
}

/// 内存模拟 EC，用于无硬件环境下的单元测试
#[derive(Default)]
pub struct MockEc {
    ram: Mutex<std::collections::HashMap<u16, u8>>,
}

impl MockEc {
    pub fn new() -> Self { Self::default() }
}

impl EcAccess for MockEc {
    fn read_ram(&self, _ports: &EcPorts, offset: u16) -> Result<u8> {
        Ok(*self.ram.lock().unwrap().get(&offset).unwrap_or(&0))
    }
    fn write_ram(&self, _ports: &EcPorts, offset: u16, value: u8) -> Result<()> {
        self.ram.lock().unwrap().insert(offset, value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pwm_scaling_matches_gpd_fan() {
        let ec = MockEc::new();
        let p = EcPorts::default();
        ec.write_pwm(&p, 0x1809, 184, 128).unwrap();
        // (128 * 183 + 127)/255 + 1 = 92 + 1 = 93
        assert_eq!(ec.read_ram(&p, 0x1809).unwrap(), 93);
        assert!((ec.read_pwm(&p, 0x1809, 184).unwrap() as i32 - 128).abs() <= 1);
        ec.write_pwm(&p, 0x047A, 244, 255).unwrap();
        assert_eq!(ec.read_ram(&p, 0x047A).unwrap(), 244);
    }
    #[test]
    fn rpm_reads_big_endian() {
        let ec = MockEc::new();
        let p = EcPorts::default();
        ec.write_ram(&p, 0x0218, 0x12).unwrap();
        ec.write_ram(&p, 0x0219, 0x34).unwrap();
        assert_eq!(ec.read_rpm(&p, 0x0218).unwrap(), 0x1234);
    }
}
