pub mod bridge;
pub mod read_file;

#[no_mangle]
pub extern "C" fn variant1_host_services_abi() -> u32 {
    1
}
