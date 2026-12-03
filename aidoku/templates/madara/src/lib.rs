#![no_std]

use aidoku::{
	alloc::{borrow::ToOwned, format, string::{String, ToString}, vec, vec::Vec},
	imports::{html::Element, net::Request, std::{current_date, parse_date_with_options}},
	prelude::*,
	Chapter, ContentRating, DeepLinkHandler, DeepLinkResult, FilterValue, ImageRequestProvider,
	Home, HomeComponent, HomeComponentValue, HomeLayout, Listing, ListingProvider, Manga,
	MangaPageResult, MangaStatus, Page, PageContent, Result, Source, UpdateStrategy,
};
use core::marker::PhantomData;

#[derive(Clone, Copy)]
pub struct Params {
	pub base_url: &'static str,
	pub manga_path: &'static str,
	pub popular_order: &'static str,
	pub latest_order: &'static str,
	pub ajax_chapters: bool,
	/// Number chapters by their place in the site's list (oldest is 1) instead of reading numbers out of
	/// their names. For sites whose entries hold several stories, each numbered on its own.
	pub sequential_numbers: bool,
}

pub trait Impl {
	fn new() -> Self;
	fn params(&self) -> Params;
}

pub struct Madara<I: Impl> {
	inner: I,
	_marker: PhantomData<I>,
}

impl<I: Impl> Madara<I> {
	fn params(&self) -> Params {
		self.inner.params()
	}

	fn absolute_url(&self, value: &str) -> String {
		if value.starts_with("http://") || value.starts_with("https://") {
			value.into()
		} else if value.starts_with('/') {
			format!("{}{}", self.params().base_url, value)
		} else {
			format!("{}/{}", self.params().base_url, value)
		}
	}

	fn manga_key(&self, url: String) -> String {
		url.strip_prefix(self.params().base_url)
			.map(ToOwned::to_owned)
			.unwrap_or(url)
	}

	fn image_url(&self, element: &Element) -> Option<String> {
		for key in ["data-src", "data-lazy-src", "data-cfsrc", "data-manga-src"] {
			if let Some(value) = element.attr(key) {
				let value = value.trim();
				if !value.is_empty() {
					return Some(self.absolute_url(value));
				}
			}
		}
		if let Some(srcset) = element.attr("srcset") {
			if let Some(candidate) = srcset
				.split(',')
				.filter_map(|part| part.split_whitespace().next())
				.filter(|part| !part.is_empty())
				.next_back()
			{
				return Some(self.absolute_url(candidate));
			}
		}
		element
			.attr("abs:src")
			.or_else(|| element.attr("src"))
			.filter(|value| !value.trim().is_empty())
			.map(|value| self.absolute_url(value.trim()))
	}

	fn parse_cards(&self, document: &aidoku::imports::html::Document) -> Vec<Manga> {
		document
			.select("div.page-item-detail, .manga__item, .c-tabs-item__content, .manga-item")
			.map(|elements| {
				elements
					.filter_map(|element| {
						let link = element
							.select_first(".mdr-cg-title a, .post-title a, a.manga-item__link, h3 a, h2 a")?;
						let title = link.own_text().filter(|text| !text.trim().is_empty())
							.or_else(|| link.text())?
							.trim()
							.to_owned();
						if title.is_empty() {
							return None;
						}
						let href = link.attr("abs:href").or_else(|| link.attr("href"))?;
						let cover = element.select_first("img").and_then(|image| self.image_url(&image));
						Some(Manga {
							key: self.manga_key(self.absolute_url(&href)),
							title,
							cover,
							content_rating: ContentRating::NSFW,
							..Default::default()
						})
					})
					.collect()
			})
			.unwrap_or_default()
	}

	fn browse(&self, order: &str, page: i32, query: Option<&str>) -> Result<MangaPageResult> {
		let params = self.params();
		let mut url = if query.is_some() {
			if page > 1 {
				format!("{}/page/{page}/", params.base_url)
			} else {
				format!("{}/", params.base_url)
			}
		} else if page > 1 {
			format!("{}/{}/page/{page}/", params.base_url, params.manga_path)
		} else {
			format!("{}/{}/", params.base_url, params.manga_path)
		};

		let mut query_params = aidoku::helpers::uri::QueryParameters::new();
		if let Some(query) = query.filter(|query| !query.trim().is_empty()) {
			query_params.push("s", Some(query));
			query_params.push("post_type", Some("wp-manga"));
		}
		if !order.is_empty() {
			query_params.push("m_orderby", Some(order));
		}
		if !query_params.is_empty() {
			url.push('?');
			url.push_str(&query_params.to_string());
		}

		let document = Request::get(url)?.html()?;
		let entries = self.parse_cards(&document);
		let has_next_page = document
			.select_first("div.nav-previous, a.nextpostslink, a[rel=next], .pagination .next, #navigation-ajax")
			.is_some();
		Ok(MangaPageResult { entries, has_next_page })
	}

	fn parse_chapters(
		&self,
		document: &aidoku::imports::html::Document,
		manga_url: &str,
	) -> Vec<Chapter> {
		let sequential = self.params().sequential_numbers;
		let mut chapters = document
			.select("li.wp-manga-chapter")
			.map(|elements| {
				elements
					.filter_map(|element| {
						let link = element.select_first("a")?;
						// Locked premium chapters link to "#" until bought.
						let raw_href = link.attr("href").unwrap_or_default();
						let raw_href = raw_href.trim();
						if raw_href.is_empty() || raw_href.starts_with('#') || raw_href.starts_with("javascript:") {
							return None;
						}
						let href = link.attr("abs:href").filter(|value| !value.is_empty()).unwrap_or_else(|| raw_href.into());
						// The row can also hold "NEW" and page-count labels; the name has its own element in newer themes.
						let title = element
							.select_first(".mdr-ct-name, .chapter-name")
							.and_then(|name| name.text())
							.or_else(|| link.own_text())
							.filter(|text| !text.trim().is_empty())
							.or_else(|| link.text())
							.map(|text| collapse_whitespace(&text))
							.filter(|text| !text.is_empty());
						let chapter_number = if sequential {
							None
						} else {
							title.as_deref().and_then(chapter_number_from_name)
						};
						let date_uploaded = element
							.select_first("img:not(.thumb)")
							.and_then(|image| image.attr("alt"))
							.and_then(|value| parse_release_date(&value))
							.or_else(|| element.select_first("span a[title]").and_then(|link| link.attr("title")).and_then(|value| parse_release_date(&value)))
							.or_else(|| {
								let release = element.select_first(".chapter-release-date, .chapter-release, .mdr-ct-date, time")?;
								release.attr("datetime").and_then(|value| parse_release_date(&value))
									.or_else(|| release.attr("title").and_then(|value| parse_release_date(&value)))
									.or_else(|| release.select_first("[datetime]").and_then(|date| date.attr("datetime")).and_then(|value| parse_release_date(&value)))
									.or_else(|| release.select_first("[title]").and_then(|date| date.attr("title")).and_then(|value| parse_release_date(&value)))
									.or_else(|| release.text().and_then(|value| parse_release_date(&value)))
							});
						Some(Chapter {
							key: self.absolute_url(&href),
							title,
							chapter_number,
							date_uploaded,
							url: Some(self.absolute_url(&href)),
							language: Some("en".into()),
							..Default::default()
						})
					})
					.collect::<Vec<_>>()
			})
			.unwrap_or_default();
		if chapters.is_empty() {
			return vec![Chapter {
				key: manga_url.into(),
				title: Some("Chapter".into()),
				chapter_number: Some(1.0),
				url: Some(manga_url.into()),
				language: Some("en".into()),
				..Default::default()
			}];
		}
		if sequential {
			// The site lists newest first.
			let count = chapters.len();
			for (index, chapter) in chapters.iter_mut().enumerate() {
				chapter.chapter_number = Some((count - index) as f32);
			}
		}
		chapters
	}

	fn page_urls(&self, document: &aidoku::imports::html::Document) -> Vec<String> {
		let collect = |selector: &str| {
			document
				.select(selector)
				.map(|elements| elements.filter_map(|element| self.image_url(&element)).collect::<Vec<_>>())
				.unwrap_or_default()
		};
		let pages = collect("div.page-break img, li.blocks-gallery-item img");
		if !pages.is_empty() {
			return pages;
		}
		collect(".reading-content img, .chapter-content img")
	}
}

impl<I: Impl> Source for Madara<I> {
	fn new() -> Self {
		Self {
			inner: I::new(),
			_marker: PhantomData,
		}
	}

	fn get_search_manga_list(
		&self,
		query: Option<String>,
		page: i32,
		_filters: Vec<FilterValue>,
	) -> Result<MangaPageResult> {
		self.browse("", page, query.as_deref())
	}

	fn get_manga_update(
		&self,
		mut manga: Manga,
		_needs_details: bool,
		needs_chapters: bool,
	) -> Result<Manga> {
		let manga_url = self.absolute_url(&manga.key);
		let document = Request::get(&manga_url)?.html()?;

		manga.title = document
			.select_first("div.post-title h3, div.post-title h1, #manga-title > h1, .mdr-ci-title, h1")
			.and_then(|element| element.own_text().filter(|text| !text.trim().is_empty()).or_else(|| element.text()))
			.map(|title| collapse_whitespace(&title))
			.filter(|title| !title.is_empty())
			.unwrap_or(manga.title);
		manga.cover = document
			.select_first(".mdr-ci-cover img, div.summary_image img, .summary_image img, .manga-thumb img")
			.and_then(|element| self.image_url(&element))
			.or(manga.cover);
		manga.authors = collect_text(
			&document,
			".mdr-ci-details dt:contains(Author) + dd a, div.author-content > a, div.manga-authors > a, a[href*='/author/']",
		);
		manga.artists = collect_text(
			&document,
			".mdr-ci-details dt:contains(Artist) + dd a, div.artist-content > a, a[href*='/artist/']",
		);
		manga.description = document
			.select_first("div.description-summary div.summary__content, div.summary_content div.manga-excerpt, .description-summary")
			.and_then(|element| element.text())
			.filter(|value| !value.trim().is_empty());
		manga.tags = collect_text(
			&document,
			".mdr-ci-details dt:contains(Genre) + dd a, .mdr-ci-details dt:contains(Tag) + dd a, div.genres-content a, div.tags-content a, a[href*='/manga-genre/'], a[href*='/tag/']",
		);
		manga.status = document
			.select_first(".mdr-ci-pill[class*=status-]")
			.and_then(|element| element.text())
			.map(|status| status_from_text(&status))
			.filter(|status| *status != MangaStatus::Unknown)
			.or_else(|| {
				document
					.select("div.summary-heading:contains(Status) + div, div.summary-content")
					.and_then(|elements| elements.filter_map(|element| element.text()).map(|text| status_from_text(&text)).find(|status| *status != MangaStatus::Unknown))
			})
			.unwrap_or(MangaStatus::Unknown);
		manga.url = Some(manga_url.clone());
		manga.content_rating = ContentRating::NSFW;

		if needs_chapters {
			let chapter_document = if self.params().ajax_chapters {
				Request::post(format!("{}/ajax/chapters/", manga_url.trim_end_matches('/')))?
					.header("X-Requested-With", "XMLHttpRequest")
					.header("Referer", manga_url.as_str())
					.body("")
					.html()?
			} else {
				document
			};
			manga.chapters = Some(self.parse_chapters(&chapter_document, &manga_url));
		}

		Ok(manga)
	}

	fn get_page_list(&self, _manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
		let chapter_url = self.absolute_url(&chapter.key);
		let mut document = Request::get(&chapter_url)?.html()?;
		// Paged reading mode shows one image at a time; the list style has them all.
		if document.select_first("#single-pager").is_some() {
			let separator = if chapter_url.contains('?') { '&' } else { '?' };
			document = Request::get(format!("{chapter_url}{separator}style=list"))?.html()?;
		}
		let mut seen = Vec::new();
		let pages = self
			.page_urls(&document)
			.into_iter()
			.filter(|url| {
				if seen.contains(url) {
					false
				} else {
					seen.push(url.clone());
					true
				}
			})
			.map(|url| Page {
				content: PageContent::url(url),
				..Default::default()
			})
			.collect::<Vec<_>>();
		if pages.is_empty() {
			if document.select_first(".content-blocked.login-required").is_some() {
				bail!("This chapter needs an account. Log in on the website in Web View, then try again.");
			}
			bail!("No pages found. The website layout may have changed.");
		}
		Ok(pages)
	}
}

impl<I: Impl> ListingProvider for Madara<I> {
	fn get_manga_list(&self, listing: Listing, page: i32) -> Result<MangaPageResult> {
		match listing.id.as_str() {
			"popular" => self.browse(self.params().popular_order, page, None),
			"latest" | "recent" => self.browse(self.params().latest_order, page, None),
			_ => bail!("Unknown listing"),
		}
	}
}

impl<I: Impl> Home for Madara<I> {
	fn get_home(&self) -> Result<HomeLayout> {
		let params = self.params();
		let popular = self.browse(params.popular_order, 1, None)?.entries;
		let latest = self.browse(params.latest_order, 1, None)?.entries;
		Ok(home_layout(popular, latest))
	}
}

pub fn home_layout(popular: Vec<Manga>, latest: Vec<Manga>) -> HomeLayout {
	HomeLayout {
		components: vec![
			HomeComponent {
				title: Some("Popular".into()),
				subtitle: None,
				value: HomeComponentValue::BigScroller {
					entries: popular,
					auto_scroll_interval: Some(6.0),
				},
			},
			HomeComponent {
				title: Some("Latest Updates".into()),
				subtitle: None,
				value: HomeComponentValue::MangaList {
					ranking: false,
					page_size: Some(20),
					entries: latest.into_iter().map(Into::into).collect(),
					listing: Some(Listing {
						id: "latest".into(),
						name: "Latest".into(),
						..Default::default()
					}),
				},
			},
		],
	}
}

impl<I: Impl> ImageRequestProvider for Madara<I> {
	fn get_image_request(
		&self,
		url: String,
		_context: Option<aidoku::PageContext>,
	) -> Result<Request> {
		Ok(Request::get(url)?.header("Referer", &format!("{}/", self.params().base_url)))
	}
}

impl<I: Impl> DeepLinkHandler for Madara<I> {
	fn handle_deep_link(&self, url: String) -> Result<Option<DeepLinkResult>> {
		Ok(url
			.strip_prefix(self.params().base_url)
			.filter(|path| path.contains(&format!("/{}/", self.params().manga_path)))
			.map(|path| DeepLinkResult::Manga { key: path.into() }))
	}
}

fn collect_text(
	document: &aidoku::imports::html::Document,
	selector: &str,
) -> Option<Vec<String>> {
	document.select(selector).and_then(|elements| {
		let values = elements
			.filter_map(|element| element.text())
			.map(|text| text.trim().to_owned())
			.filter(|text| !text.is_empty())
			.collect::<Vec<_>>();
		(!values.is_empty()).then_some(values)
	})
}

fn status_from_text(value: &str) -> MangaStatus {
	let value = value.to_ascii_lowercase();
	if value.contains("completed") || value.contains("complete") {
		MangaStatus::Completed
	} else if value.contains("ongoing") || value.contains("on-going") {
		MangaStatus::Ongoing
	} else if value.contains("hiatus") || value.contains("hold") {
		MangaStatus::Hiatus
	} else if value.contains("cancel") {
		MangaStatus::Cancelled
	} else {
		MangaStatus::Unknown
	}
}

fn collapse_whitespace(value: &str) -> String {
	value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The chapter number a name states: after "Chapter", "Ch.", "Episode" or "Ep.", else a leading number
/// ("7 . Title"). Page counts and other numbers in the name are ignored.
pub fn chapter_number_from_name(name: &str) -> Option<f32> {
	let lower = name.to_ascii_lowercase();
	for keyword in ["chapter", "chap.", "chap", "ch.", "ch ", "episode", "ep.", "ep "] {
		let mut search = lower.as_str();
		while let Some(index) = search.find(keyword) {
			let before = search[..index].chars().next_back();
			let rest = &search[index + keyword.len()..];
			if before.is_none_or(|ch| !ch.is_ascii_alphanumeric()) {
				let trimmed = rest.trim_start_matches([' ', '.', ':', '#', '-']);
				if trimmed.starts_with(|ch: char| ch.is_ascii_digit()) {
					return extract_number(trimmed);
				}
			}
			search = rest;
		}
	}
	let trimmed = lower.trim_start();
	if trimmed.starts_with(|ch: char| ch.is_ascii_digit()) {
		let digits_end = trimmed.find(|ch: char| !(ch.is_ascii_digit() || ch == '.')).unwrap_or(trimmed.len());
		let rest = &trimmed[digits_end..];
		// "12 pages", "3D" and the like aren't chapter numbers.
		if !rest.trim_start().starts_with("page") && !rest.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
			return extract_number(trimmed);
		}
	}
	None
}

fn extract_number(value: &str) -> Option<f32> {
	let mut found = String::new();
	let mut started = false;
	for ch in value.chars() {
		if ch.is_ascii_digit() || (started && ch == '.') {
			found.push(ch);
			started = true;
		} else if started {
			break;
		}
	}
	found.trim_end_matches('.').parse().ok()
}

/// Dates supplied by the website only; absent/unrecognized dates remain absent.
pub fn parse_release_date(value: &str) -> Option<i64> {
	let value = value.trim();
	if value.is_empty() { return None; }
	for format in [
		"yyyy-MM-dd'T'HH:mm:ss.SSSSSSXXXXX", "yyyy-MM-dd'T'HH:mm:ss.SSSXXXXX",
		"yyyy-MM-dd'T'HH:mm:ssXXXXX", "yyyy-MM-dd HH:mm:ss", "yyyy-MM-dd",
		"MMMM d, yyyy", "MMM d, yyyy", "d MMMM yyyy", "d MMM yyyy", "MM/dd/yyyy",
	] {
		if let Some(timestamp) = parse_date_with_options(value, format, "en_US_POSIX", "UTC") {
			return Some(timestamp);
		}
	}
	let lower = value.to_ascii_lowercase();
	let seconds = if lower.starts_with("today") { Some(0) }
		else if lower.starts_with("yesterday") { Some(86_400) }
		else if lower.ends_with("ago") {
			let mut words = lower.split_whitespace();
			let count: i64 = words.next()?.parse().ok()?;
			let unit = words.next()?;
			let multiplier = match unit {
				"second" | "seconds" => 1,
				"minute" | "minutes" => 60,
				"hour" | "hours" => 3_600,
				"day" | "days" => 86_400,
				"week" | "weeks" => 604_800,
				"month" | "months" => 2_592_000,
				"year" | "years" => 31_536_000,
				_ => return None,
			};
			(count >= 0).then(|| count.checked_mul(multiplier)).flatten()
		} else { None };
	seconds.and_then(|seconds| current_date().checked_sub(seconds))
}
