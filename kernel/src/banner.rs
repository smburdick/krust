use crate::println;

const BANNER: &str = r#"
 _  __ ____  _   _ ____  _____     o---o---o---o
| |/ /|  _ \| | | / ___||_   _|    | Z | X | Z |
| ' / | |_) | | | \___ \  | |      o---o---o---o
| . \ |  _ <| |_| |___) | | |      | X | * | X |
|_|\_\|_| \_\\___/|____/  |_|      o---o---o---o

  real-time QEC decoding kernel  |  |0_L>  |  MMU on, W^X
"#;

pub fn print_banner() {
    for line in BANNER.lines() {
        println!("{}", line);
    }
}
