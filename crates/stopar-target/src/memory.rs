//! Čtení a zápis přes `/proc/pid/mem`. Práva se kontrolují jen při otevření, takže fd z helperu
//! funguje i v procesu, který by si ho sám otevřít nesměl.

use crate::Result;
use std::{
    fs::{File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::fs::FileExt,
    },
};

#[derive(Debug)]
pub struct Memory {
    pid: i32,
    file: File,
}

impl AsRawFd for Memory {
    fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Memory {
    /// Přímý přístup bez helperu.
    pub fn open(pid: i32) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(format!("/proc/{pid}/mem"))?;
        Ok(Self { pid, file })
    }

    /// Fd otevřený helperem.
    pub fn from_fd(pid: i32, fd: OwnedFd) -> Self {
        Self { pid, file: fd.into() }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Přečte, co jde; vrací počet bajtů. Nula znamená nečitelnou adresu.
    pub fn read_partial(&self, addr: u64, buf: &mut [u8]) -> usize {
        let mut done = 0;
        while done < buf.len() {
            match self.file.read_at(&mut buf[done..], addr.wrapping_add(done as u64)) {
                Ok(n) if n > 0 => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        done
    }

    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<()> {
        Ok(self.file.read_exact_at(buf, addr)?)
    }

    pub fn read_vec(&self, addr: u64, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0; len];
        self.read(addr, &mut buf)?;
        Ok(buf)
    }

    /// Zapíše i do paměti bez práva zápisu (kód), stejně jako debugger.
    pub fn write(&self, addr: u64, bytes: &[u8]) -> Result<()> {
        Ok(self.file.write_all_at(bytes, addr)?)
    }

    pub fn read_array<const N: usize>(&self, addr: u64) -> Result<[u8; N]> {
        let mut buf = [0; N];
        self.read(addr, &mut buf)?;
        Ok(buf)
    }

    pub fn read_u16(&self, addr: u64) -> Result<u16> {
        self.read_array(addr).map(u16::from_le_bytes)
    }

    pub fn read_u32(&self, addr: u64) -> Result<u32> {
        self.read_array(addr).map(u32::from_le_bytes)
    }

    pub fn read_u64(&self, addr: u64) -> Result<u64> {
        self.read_array(addr).map(u64::from_le_bytes)
    }
}
