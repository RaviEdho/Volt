use super::Runtime;

pub struct Package {
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub archive_root: &'static str,
    pub size_bytes: u64,
}

// Sizes are the byte lengths of the pinned files, for display only.
// PHP for Windows sha256sum.txt, Apache Lounge .zip.txt/WinGet, and the
// Chocolatey MySQL recipes supply the pinned hashes. ZIPs come from the vendors.
impl Runtime {
    pub fn packages(self) -> &'static [Package] {
        match self {
            Self::Php => &[
                Package {
                    version: "8.4.28",
                    url: "https://downloads.php.net/~windows/releases/php-8.4.28-Win32-vs17-x64.zip",
                    sha256: "59ccaa095d0f0c3fbb9f7e2bfd86713ebac032d5783cc22bc8934e2285629999",
                    archive_root: "",
                    size_bytes: 35_555_433,
                },
                Package {
                    version: "8.3.37",
                    url: "https://downloads.php.net/~windows/releases/php-8.3.37-Win32-vs16-x64.zip",
                    sha256: "07984bdcfd4391888954c2e73b1cf2c0d403cfa5fd8cb32ad60ddcd854c6b7de",
                    archive_root: "",
                    size_bytes: 34_336_253,
                },
            ],
            Self::Apache => &[
                Package {
                    version: "2.4.71",
                    url: "https://www.apachelounge.com/download/VS18/binaries/httpd-2.4.71-261112-Win64-VS18.zip",
                    sha256: "44961a929dff16b767b3adbcea55760a942a00239b2891dc55806be34029e1fc",
                    archive_root: "Apache24",
                    size_bytes: 14_518_924,
                },
                Package {
                    version: "2.4.57",
                    url: "https://www.apachelounge.com/download/VS16/binaries/httpd-2.4.57-win64-VS16.zip",
                    sha256: "210b8d3610729b5da8b223ce914eaf5f553d77f8eee106b5804e6271c3ab15e2",
                    archive_root: "Apache24",
                    size_bytes: 10_997_681,
                },
            ],
            Self::Mysql => &[
                Package {
                    version: "8.4.13",
                    url: "https://cdn.mysql.com/Downloads/MySQL-8.4/mysql-8.4.13-winx64.zip",
                    sha256: "e9cd98b1d23f122987b1afca26ad942efec5891481103d48ae3cde237fa3ea54",
                    archive_root: "mysql-8.4.13-winx64",
                    size_bytes: 281_154_912,
                },
                Package {
                    version: "8.4.6",
                    url: "https://cdn.mysql.com/archives/mysql-8.4/mysql-8.4.6-winx64.zip",
                    sha256: "b6c152f9f3aaa7294eb47db698e47974d37b261bf3cab4f90dc1243bb5ecd204",
                    archive_root: "mysql-8.4.6-winx64",
                    size_bytes: 260_772_595,
                },
            ],
            // Standalone PHARs from getcomposer.org; no extraction is needed.
            Self::Composer => &[
                Package {
                    version: "2.11.3",
                    url: "https://getcomposer.org/download/2.11.3/composer.phar",
                    sha256: "04f8b003da4e3a2459056591fbfebd02b4dc3e5adeb158616b90cf55a65113ec",
                    archive_root: "",
                    size_bytes: 3_820_169,
                },
                Package {
                    version: "2.11.2",
                    url: "https://getcomposer.org/download/2.11.2/composer.phar",
                    sha256: "dd158c0afd41d15fac89e1b4e47b5d42911fe316c3687cd5edac98319b25d028",
                    archive_root: "",
                    size_bytes: 3_815_650,
                },
                Package {
                    version: "2.2.33",
                    url: "https://getcomposer.org/download/2.2.33/composer.phar",
                    sha256: "3f0f2015a715f39cf0d8f9fd14ff5f9c675d965bd042301ea18b20b95f565423",
                    archive_root: "",
                    size_bytes: 2_441_650,
                },
            ],
        }
    }
}
