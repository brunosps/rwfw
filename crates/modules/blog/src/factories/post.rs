use rwfw_core::testing::fake::faker::lorem::en::{Paragraph, Sentence};
use rwfw_core::testing::{Factory, UserFactory};
use uuid::Uuid;

use crate::models::post::Post;

/// A post, by an author of its own unless the test names one:
///
/// ```ignore
/// let post = PostFactory::new().title("Hello").create(&app).await;
/// let drafts = PostFactory::new().draft().create_many(&app, 3).await;
/// ```
#[derive(Clone, Debug, Factory)]
#[factory(model = Post, timestamps)]
pub struct PostFactory {
    #[factory(fake = Sentence(2..5))]
    pub title: String,
    #[factory(fake = Paragraph(1..3))]
    pub body: String,
    #[factory(belongs_to = UserFactory)]
    pub author_id: Uuid,
    #[factory(default = true)]
    pub published: bool,
}

impl PostFactoryBuilder {
    /// A post that is not published yet.
    pub fn draft(self) -> Self {
        self.published(false)
    }
}
